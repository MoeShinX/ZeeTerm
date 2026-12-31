//! 真实 POSIX `sh` 测试辅助器（H6 / H7 / H8 / H17）：
//! 把生产代码生成的脚本原封不动通过 `script_stdin` 喂给本机真实的 `sh -s`（含真实 `find`、`ln`、`kill`、`printf`）执行。
//! - Linux 上必须存在 `/bin/sh`，找不到直接测试失败（严禁静默跳过）；
//! - macOS 上跳过：这些脚本只在 Linux 服务器上运行，要用 GNU `find` / `ln` / `mv` 和 `/proc`；
//! - Windows 上优先查找 Git for Windows 的 POSIX `sh.exe`（并注入 `/usr/bin:/bin` 与 `MSYS=winsymlinks:sys`），
//!   仅当机器上完全没有 POSIX `sh` 时才打印明确跳过信息。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::error::{reason_keys as rk, Reason, ZeetermError};
use crate::sftp::direct_copy::DirectHost;
use crate::ssh::connection::{script_stdin, ExecCapture, ExecStreamCapture, ExecStreamKind};
use crate::ssh::BoxFuture;

pub(crate) fn find_posix_sh() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        println!("SKIP real-sh test on macOS: scripts target Linux servers (GNU tools, /proc)");
        return None;
    }
    if cfg!(unix) {
        let p = PathBuf::from("/bin/sh");
        if p.exists() {
            return Some(p);
        }
        if cfg!(target_os = "linux") {
            panic!("Linux test environment must have /bin/sh for real-sh tests");
        }
    }

    if cfg!(windows) {
        for candidate in [
            r"C:\Program Files\Git\usr\bin\sh.exe",
            r"C:\Program Files (x86)\Git\usr\bin\sh.exe",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
        let mut probe_cmd = Command::new("sh");
        probe_cmd.args(["-c", "printf ok"]);
        crate::process_util::hide_console(&mut probe_cmd);
        if let Ok(out) = probe_cmd.output() {
            if out.status.success() && out.stdout == b"ok" {
                return Some(PathBuf::from("sh"));
            }
        }
        println!("SKIP real-sh test on Windows: POSIX sh not found");
        return None;
    }

    None
}

pub(crate) struct RealLocalShHost {
    sh_bin: PathBuf,
    extra_path_dir: Option<PathBuf>,
}

impl RealLocalShHost {
    pub(crate) fn try_new() -> Option<Self> {
        let sh_bin = find_posix_sh()?;
        Ok::<Self, ()>(Self {
            sh_bin,
            extra_path_dir: None,
        })
        .ok()
    }

    pub(crate) fn with_prepended_bin_dir(mut self, dir: PathBuf) -> Self {
        self.extra_path_dir = Some(dir);
        self
    }

    fn build_command(&self) -> Command {
        let mut cmd = Command::new(&self.sh_bin);
        crate::process_util::hide_console(&mut cmd);
        cmd.arg("-s")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if cfg!(windows) {
            cmd.env("MSYS", "winsymlinks:sys");
            let mut path_parts: Vec<PathBuf> = Vec::new();
            if let Some(extra) = &self.extra_path_dir {
                path_parts.push(extra.clone());
            }
            if let Some(bin_dir) = self.sh_bin.parent() {
                path_parts.push(bin_dir.to_path_buf());
            }
            if let Some(existing) = std::env::var_os("PATH") {
                path_parts.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(path_parts) {
                cmd.env("PATH", joined);
            }
        } else if let Some(extra) = &self.extra_path_dir {
            let mut path_parts = vec![extra.clone()];
            if let Some(existing) = std::env::var_os("PATH") {
                path_parts.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(path_parts) {
                cmd.env("PATH", joined);
            }
        }
        cmd
    }

    pub(crate) fn run_sync(&self, script: &str) -> ExecCapture {
        let started = Instant::now();
        let mut child = self.build_command().spawn().expect("spawn POSIX sh -s");
        if let Some(mut stdin) = child.stdin.take() {
            let payload = script_stdin(script);
            let _ = stdin.write_all(&payload);
        }
        let out = child.wait_with_output().expect("wait POSIX sh -s");
        #[cfg(unix)]
        let exit_code = {
            use std::os::unix::process::ExitStatusExt;
            out.status
                .code()
                .map(|c| c as u32)
                .or_else(|| out.status.signal().map(|sig| (128 + sig) as u32))
        };
        #[cfg(not(unix))]
        let exit_code = out.status.code().map(|c| c as u32);
        ExecCapture {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            stdout_truncated_bytes: 0,
            stderr_truncated_bytes: 0,
            exit_code,
            timed_out: false,
            cancelled: false,
            duration_ms: started.elapsed().as_millis() as u64,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn to_posix_path(&self, host_path: &Path) -> String {
        if cfg!(unix) {
            return host_path.to_str().expect("utf8 path").to_owned();
        }
        if let Some(bin_dir) = self.sh_bin.parent() {
            let cygpath = bin_dir.join("cygpath.exe");
            if cygpath.is_file() {
                let mut cyg_cmd = Command::new(cygpath);
                cyg_cmd.arg("-u").arg(host_path);
                crate::process_util::hide_console(&mut cyg_cmd);
                if let Ok(out) = cyg_cmd.output() {
                    if out.status.success() {
                        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                        if !s.is_empty() {
                            return s;
                        }
                    }
                }
            }
        }
        host_path.to_string_lossy().replace('\\', "/")
    }

    /// 启动一个带 `ZT_TASK=<tag>` 环境变量的真实后台 `sh` 子进程，等它安装好信号处理并输出 `READY\n` 后返回收割线程句柄。
    pub(crate) fn spawn_tagged_ready_process(
        &self,
        tag: &str,
        body_after_ready: &str,
    ) -> std::thread::JoinHandle<std::io::Result<std::process::ExitStatus>> {
        let mut cmd = self.build_command();
        cmd.env("ZT_TASK", tag);
        let mut child = cmd.spawn().expect("spawn tagged sh");
        if let Some(mut stdin) = child.stdin.take() {
            let script = format!("trap '' TERM\nprintf 'READY\\n'\n{body_after_ready}\n");
            let payload = script_stdin(&script);
            let _ = stdin.write_all(&payload);
        }
        let mut out = child.stdout.take().expect("tagged stdout");
        let mut line = [0u8; 6];
        out.read_exact(&mut line).expect("wait READY from child");
        assert_eq!(&line, b"READY\n");
        std::thread::spawn(move || {
            let _keep_out = out;
            child.wait()
        })
    }
}

/// 在 POSIX `sh` 侧通过 `mktemp -d` 创建、析构时通过 `rm -rf` 清理的真实临时目录。
pub(crate) struct PosixTempDir {
    host: RealLocalShHost,
    pub(crate) posix_path: String,
}

impl PosixTempDir {
    pub(crate) fn try_new() -> Option<Self> {
        let host = RealLocalShHost::try_new()?;
        let cap = host.run_sync("d=$(mktemp -d) && printf '%s' \"$d\"");
        assert_eq!(cap.exit_code, Some(0), "mktemp -d failed: {}", cap.stderr);
        let posix_path = cap.stdout.trim().to_owned();
        assert!(posix_path.starts_with('/'), "bad mktemp path: {posix_path}");
        Some(Self { host, posix_path })
    }

    pub(crate) fn host(&self) -> &RealLocalShHost {
        &self.host
    }
}

impl Drop for PosixTempDir {
    fn drop(&mut self) {
        let q = crate::sftp::server_copy::shell_quote(&self.posix_path);
        let _ = self.host.run_sync(&format!("rm -rf -- {q}"));
    }
}

impl DirectHost for RealLocalShHost {
    fn server_key(&self) -> &str {
        "local@real-sh:22"
    }

    fn connection_epoch(&self) -> u64 {
        1
    }

    fn is_closed(&self) -> bool {
        false
    }

    fn exec_script<'a>(
        &'a self,
        script: &'a str,
        wait: Duration,
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<ExecCapture, ZeetermError>> {
        Box::pin(async move {
            if cancel.load(Ordering::SeqCst) {
                return Ok(ExecCapture {
                    stdout: String::new(),
                    stderr: String::new(),
                    stdout_truncated_bytes: 0,
                    stderr_truncated_bytes: 0,
                    exit_code: None,
                    timed_out: false,
                    cancelled: true,
                    duration_ms: 0,
                });
            }
            let started = Instant::now();
            let mut child = self.build_command().spawn().map_err(|e| {
                ZeetermError::Shell(Reason::new(
                    rk::EXEC_FAILED,
                    format!("spawn sh failed: {e}"),
                ))
            })?;
            if let Some(mut stdin) = child.stdin.take() {
                let payload = script_stdin(script);
                let _ = stdin.write_all(&payload);
            }
            loop {
                if cancel.load(Ordering::SeqCst) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(ExecCapture {
                        stdout: String::new(),
                        stderr: String::new(),
                        stdout_truncated_bytes: 0,
                        stderr_truncated_bytes: 0,
                        exit_code: None,
                        timed_out: false,
                        cancelled: true,
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                }
                if started.elapsed() >= wait {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(ExecCapture {
                        stdout: String::new(),
                        stderr: String::new(),
                        stdout_truncated_bytes: 0,
                        stderr_truncated_bytes: 0,
                        exit_code: None,
                        timed_out: true,
                        cancelled: false,
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                }
                if let Some(_status) = child.try_wait().ok().flatten() {
                    let mut stdout = Vec::new();
                    let mut stderr = Vec::new();
                    if let Some(mut o) = child.stdout.take() {
                        let _ = o.read_to_end(&mut stdout);
                    }
                    if let Some(mut e) = child.stderr.take() {
                        let _ = e.read_to_end(&mut stderr);
                    }
                    let status = child.wait().ok();
                    let exit_code = status.and_then(|s| s.code()).map(|c| c as u32);
                    return Ok(ExecCapture {
                        stdout: String::from_utf8_lossy(&stdout).into_owned(),
                        stderr: String::from_utf8_lossy(&stderr).into_owned(),
                        stdout_truncated_bytes: 0,
                        stderr_truncated_bytes: 0,
                        exit_code,
                        timed_out: false,
                        cancelled: false,
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    }

    fn exec_script_streaming<'a>(
        &'a self,
        script: &'a str,
        idle_timeout: Option<Duration>,
        tail_bytes: usize,
        cancel: &'a AtomicBool,
        on_chunk: &'a (dyn Fn(ExecStreamKind, &[u8]) + Send + Sync),
    ) -> BoxFuture<'a, Result<ExecStreamCapture, ZeetermError>> {
        Box::pin(async move {
            let started = Instant::now();
            let mut child = self.build_command().spawn().map_err(|e| {
                ZeetermError::Shell(Reason::new(
                    rk::EXEC_FAILED,
                    format!("spawn sh failed: {e}"),
                ))
            })?;
            if let Some(mut stdin) = child.stdin.take() {
                let payload = script_stdin(script);
                let _ = stdin.write_all(&payload);
            }
            let mut stdout_pipe = child.stdout.take().expect("stdout pipe");
            let mut stderr_pipe = child.stderr.take().expect("stderr pipe");

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(ExecStreamKind, Vec<u8>)>();
            let tx_out = tx.clone();
            let out_handle = std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stdout_pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let _ = tx_out.send((ExecStreamKind::Stdout, buf[..n].to_vec()));
                }
            });
            let err_handle = std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr_pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let _ = tx.send((ExecStreamKind::Stderr, buf[..n].to_vec()));
                }
            });

            let mut last_activity = Instant::now();
            let mut out_bytes: Vec<u8> = Vec::new();
            let mut err_bytes: Vec<u8> = Vec::new();

            loop {
                while let Ok((kind, chunk)) = rx.try_recv() {
                    if !chunk.is_empty() {
                        last_activity = Instant::now();
                    }
                    on_chunk(kind, &chunk);
                    match kind {
                        ExecStreamKind::Stdout => out_bytes.extend_from_slice(&chunk),
                        ExecStreamKind::Stderr => err_bytes.extend_from_slice(&chunk),
                    }
                }

                if cancel.load(Ordering::SeqCst) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: out_bytes.len() as u64,
                        stderr_total_bytes: err_bytes.len() as u64,
                        exit_code: None,
                        timed_out: false,
                        cancelled: true,
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                }
                if let Some(idle) = idle_timeout {
                    if last_activity.elapsed() >= idle {
                        let _ = child.kill();
                        let _ = child.wait();
                        let tail_of = |b: &[u8]| -> String {
                            let slice = if b.len() <= tail_bytes {
                                b
                            } else {
                                &b[b.len() - tail_bytes..]
                            };
                            String::from_utf8_lossy(slice).into_owned()
                        };
                        return Ok(ExecStreamCapture {
                            stdout_tail: tail_of(&out_bytes),
                            stderr_tail: tail_of(&err_bytes),
                            stdout_total_bytes: out_bytes.len() as u64,
                            stderr_total_bytes: err_bytes.len() as u64,
                            exit_code: None,
                            timed_out: true,
                            cancelled: false,
                            duration_ms: started.elapsed().as_millis() as u64,
                        });
                    }
                }
                if let Some(status) = child.try_wait().ok().flatten() {
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    while let Ok((kind, chunk)) = rx.try_recv() {
                        on_chunk(kind, &chunk);
                        match kind {
                            ExecStreamKind::Stdout => out_bytes.extend_from_slice(&chunk),
                            ExecStreamKind::Stderr => err_bytes.extend_from_slice(&chunk),
                        }
                    }
                    let tail_of = |b: &[u8]| -> String {
                        let slice = if b.len() <= tail_bytes {
                            b
                        } else {
                            &b[b.len() - tail_bytes..]
                        };
                        String::from_utf8_lossy(slice).into_owned()
                    };
                    return Ok(ExecStreamCapture {
                        stdout_tail: tail_of(&out_bytes),
                        stderr_tail: tail_of(&err_bytes),
                        stdout_total_bytes: out_bytes.len() as u64,
                        stderr_total_bytes: err_bytes.len() as u64,
                        exit_code: status.code().map(|c| c as u32),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    }
}
