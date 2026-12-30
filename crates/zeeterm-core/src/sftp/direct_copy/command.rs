//! P2 `rsync` 命令生成、`--files-from` + `--from0` 清单编码及保留权限目录过滤。

use std::collections::HashSet;

use crate::error::{reason_keys as rk, Reason};
use crate::sftp::direct_copy::address::validate_username;
use crate::sftp::direct_copy::probe::{DirectDirection, DirectRoute};
use crate::sftp::path as remote_path;
use crate::sftp::server_copy::shell_quote;

/// 默认的 `rsync --timeout` 秒数：链路卡死无数据时及时退出，避免永久挂起。
pub const DEFAULT_RSYNC_IO_TIMEOUT_SECS: u32 = 30;

/// 临时隐藏目录的统一命名前缀（`--partial-dir` 与 `--temp-dir` 共用同一个带任务标识的隐藏目录）。
pub const DIRECT_TEMP_DIR_PREFIX: &str = ".zeeterm-direct-tmp-";

/// 保留属性开关（与现有 SFTP 设置 `sftp_preserve_mtime`、`sftp_preserve_permissions` 一致，默认全关）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RsyncPreserveOptions {
    pub preserve_mtime: bool,
    pub preserve_permissions: bool,
}

/// 单趟 `rsync` 对目标同名文件的策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RsyncPassMode {
    /// 普通模式（目标本不存在，或按默认行为写入）。
    Normal,
    /// 「合并，同名文件跳过」：`--ignore-existing`。
    IgnoreExisting,
    /// 「覆盖」或重试时重传源已修改的旧文件：`--ignore-times`（不带 `--ignore-existing`）。
    IgnoreTimes,
}

/// 待列入 `--files-from` 的源侧相对条目（相对 `source_root`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSourceItem {
    pub rel_path: String,
    pub is_dir: bool,
}

fn unsafe_filename(detail_zh: impl Into<String>, detail_en: &str) -> Reason {
    let zh = detail_zh.into();
    Reason::new(
        rk::DIRECT_UNSAFE_FILENAME,
        format!("文件名或路径包含无法安全处理的内容（{zh}），已拒绝开始传输"),
    )
    .with("detail", detail_en)
}

/// 校验任务标识 `ZT_TASK`：仅允许 `[A-Za-z0-9_-]`，且不能以 `-` 开头。
pub fn validate_task_tag(tag: &str) -> Result<(), Reason> {
    if tag.is_empty() || tag.len() > 64 {
        return Err(unsafe_filename(
            "任务标识长度非法",
            "invalid task tag length",
        ));
    }
    if tag.starts_with('-') {
        return Err(unsafe_filename(
            "任务标识不能以 '-' 开头",
            "task tag starts with '-'",
        ));
    }
    if !tag
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
    {
        return Err(unsafe_filename(
            "任务标识含非法字符",
            "task tag contains invalid characters",
        ));
    }
    Ok(())
}

/// 生成目标基目录下带任务标识的隐藏临时目录绝对路径（同时传给 `--partial-dir` 与 `--temp-dir`）。
pub fn temp_dir_for_task(target_base_dir: &str, task_tag: &str) -> Result<String, Reason> {
    validate_task_tag(task_tag)?;
    validate_absolute_remote_path(target_base_dir, "target base directory")?;
    Ok(remote_path::join(
        target_base_dir,
        &format!("{DIRECT_TEMP_DIR_PREFIX}{task_tag}"),
    ))
}

/// 校验远端绝对路径（必须以 `/` 开头、不含空字节 `\0`）。
pub fn validate_absolute_remote_path(path: &str, role_en: &str) -> Result<(), Reason> {
    if path.is_empty() || !path.starts_with('/') {
        return Err(unsafe_filename(
            format!("路径不是绝对路径：{path}"),
            &format!("{role_en} is not an absolute path"),
        ));
    }
    if path.contains('\0') {
        return Err(unsafe_filename(
            "路径包含空字符 NUL",
            &format!("{role_en} contains NUL byte"),
        ));
    }
    Ok(())
}

/// 校验写入 `--files-from`（`--from0`）的一条相对路径：
/// - 允许空格、单双引号、`$()`、反引号、换行 `\n`、反斜杠、通配符、`-` 开头的文件名以及任意合法 UTF-8 中文/字符；
/// - 严禁空串、绝对路径、空字符 `\0`、`.` 或 `..` 路径穿越段，以及有损替换出来的不可操作名字。
pub fn validate_relative_entry(rel: &str) -> Result<(), Reason> {
    if rel.is_empty() {
        return Err(unsafe_filename("相对路径为空", "empty relative path"));
    }
    if rel.contains('\0') {
        return Err(unsafe_filename(
            "文件名包含空字符 NUL",
            "file name contains NUL byte",
        ));
    }
    if rel.starts_with('/') {
        return Err(unsafe_filename(
            "清单条目不能是绝对路径",
            "files-from entry must be relative",
        ));
    }
    let trimmed = rel.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(unsafe_filename("相对路径为空", "empty relative path"));
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(unsafe_filename(
                format!("相对路径含非法路径段：{rel}"),
                "relative path contains empty, '.', or '..' segment",
            ));
        }
    }
    Ok(())
}

/// 生成实际写入 `--files-from` 的条目列表（P2「命令」与 P0 第 10 项）：
/// - 已有目标目录（`existing_target_dirs`）**一律不放进列表**（结合 `-d --no-implied-dirs`，
///   即使开启 `-p` 保留权限，目标端已有目录的 `0750` 权限、所有者和修改时间也绝不会被源目录覆盖）；
/// - 只保留要传的普通文件，以及目标端尚不存在、需要新建的目录（按父目录在前、子项在后的稳定顺序排列）。
pub fn filter_files_from_entries(
    items: &[PlannedSourceItem],
    existing_target_dirs: &HashSet<String>,
    _preserve_permissions: bool,
) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for item in items {
        let clean = item.rel_path.trim_end_matches('/').to_owned();
        if clean.is_empty() {
            continue;
        }
        if item.is_dir {
            if existing_target_dirs.contains(&clean) {
                continue;
            }
            if seen.insert(clean.clone()) {
                dirs.push(clean);
            }
        } else if seen.insert(clean.clone()) {
            files.push(clean);
        }
    }

    // 父目录排在子目录与子文件之前，配合 `-d --no-implied-dirs` 逐级新建目录并应用源目录权限。
    dirs.sort_by(|a, b| {
        let depth_a = a.bytes().filter(|&c| c == b'/').count();
        let depth_b = b.bytes().filter(|&c| c == b'/').count();
        depth_a.cmp(&depth_b).then_with(|| a.cmp(b))
    });
    dirs.extend(files);
    dirs
}

/// 将相对路径清单编码为 `--files-from` + `--from0` 使用的 `\0` 分隔字节流。
pub fn encode_files_from_zero(entries: &[String]) -> Result<Vec<u8>, Reason> {
    let mut out = Vec::new();
    for entry in entries {
        validate_relative_entry(entry)?;
        out.extend_from_slice(entry.as_bytes());
        out.push(0);
    }
    Ok(out)
}

/// H7：单次 `printf '%b'` 写入的最大原始字节数（4096 字节），彻底绕开 `xargs` 128 KiB 单参数上限与外部进程开销。
pub const MAX_FILES_FROM_CHUNK_BYTES: usize = 4096;

/// 把一块原始字节编码为单引号安全的 POSIX `printf '%b'` 字面量：
/// - 除 `'`（`0x27`）和 `\`（`0x5C`）之外的可打印 ASCII（`0x20..=0x7E`）原样写出；
/// - 其余所有字节（含 `\0`、`\n`、`'`、`\`、UTF-8 多字节）一律编码为 4 字符 `\0ooo`（三位八进制），
///   由于 POSIX `%b` 在 `\0` 后最多消费 3 位八进制数字，紧跟 `'0'..'7'` 也不会粘连。
pub fn encode_printf_b_chunk(raw_chunk: &[u8]) -> String {
    let mut out = String::with_capacity(raw_chunk.len() * 2);
    for &b in raw_chunk {
        if (0x20..=0x7E).contains(&b) && b != b'\'' && b != b'\\' {
            out.push(b as char);
        } else {
            out.push('\\');
            out.push('0');
            out.push((b'0' + ((b >> 6) & 0x07)) as char);
            out.push((b'0' + ((b >> 3) & 0x07)) as char);
            out.push((b'0' + (b & 0x07)) as char);
        }
    }
    out
}

/// H7：生成把 `--files-from` 原始字节流写入 `"$lst"` 的纯 POSIX shell 内建命令块（不经过 `xargs` 或 `sed`）。
pub fn build_files_from_write_script(raw_list: &[u8]) -> String {
    let mut script = String::from("(\n  umask 077\n  set -C\n  exec > \"$lst\" || exit 93\n");
    for chunk in raw_list.chunks(MAX_FILES_FROM_CHUNK_BYTES) {
        let escaped = encode_printf_b_chunk(chunk);
        script.push_str("  # zt-list-chunk\n  printf '%b' '");
        script.push_str(&escaped);
        script.push_str("' || exit 93\n");
    }
    script.push_str(") || exit 93\n");
    script
}

/// 从 [`build_files_from_write_script`] 生成的脚本中还原原始 `--files-from` 字节流（供纯内存假执行器与单测核对使用）。
pub fn decode_files_from_write_script(script: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut found_subshell = false;
    for line in script.lines() {
        let trimmed = line.trim();
        if trimmed == "exec > \"$lst\" || exit 93" {
            found_subshell = true;
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("printf '%b' '") else {
            continue;
        };
        let body = rest.strip_suffix("' || exit 93")?;
        let bytes = body.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                if i + 4 >= bytes.len() || bytes[i + 1] != b'0' {
                    return None;
                }
                let d0 = bytes[i + 2];
                let d1 = bytes[i + 3];
                let d2 = bytes[i + 4];
                if !(b'0'..=b'7').contains(&d0)
                    || !(b'0'..=b'7').contains(&d1)
                    || !(b'0'..=b'7').contains(&d2)
                {
                    return None;
                }
                let val =
                    u16::from(d0 - b'0') * 64 + u16::from(d1 - b'0') * 8 + u16::from(d2 - b'0');
                out.push(u8::try_from(val).ok()?);
                i += 5;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    found_subshell.then_some(out)
}

/// 拼装单趟 `rsync` 命令所需的全部参数。
#[derive(Debug, Clone)]
pub struct RsyncCommandParams {
    pub task_tag: String,
    pub route: DirectRoute,
    /// 源端基目录绝对路径（`--files-from` 条目均相对它）。
    pub source_root: String,
    /// 目标端基目录绝对路径。
    pub target_root: String,
    /// 目标端预先建好的隐藏临时目录绝对路径（同时赋给 `--partial-dir` 与 `--temp-dir`）。
    pub target_temp_dir: String,
    /// 执行机上的 `0600` 临时 SSH 配置文件路径。
    pub runner_ssh_config_path: String,
    /// 执行机上的 `0600` `--files-from` 清单文件路径。
    pub runner_files_from_path: String,
    pub preserve: RsyncPreserveOptions,
    pub pass_mode: RsyncPassMode,
    pub io_timeout_secs: u32,
}

fn ensure_trailing_slash(path: &str) -> String {
    if path.ends_with('/') {
        path.to_owned()
    } else {
        format!("{path}/")
    }
}

/// 生成在执行机 POSIX `sh`（`LC_ALL=C`、`ZT_TASK=<tag>`）里运行的单条 `rsync` 命令。
///
/// 安全约束：
/// - 绝不使用 `-a`、`--delete`、`--inplace`、`--append`、`-l`、`-D`、`-o`、`-g`；
/// - 固定带 `-s`（保护远端参数不被对端登录 shell 二次展开）、`-d --no-implied-dirs`、`--omit-dir-times`、
///   `--no-inc-recursive`、`--timeout`、`--info=progress2 --outbuf=N`、`--files-from` + `--from0`；
/// - 对端通过 `--rsync-path='env ZT_TASK=<tag> rsync'` 注入环境变量标识；
/// - SSH 通过 `-e 'ssh -F <cfg> -p <port>'` 强制走临时 `0600` 安全配置；
/// - 所有路径与参数全部经过 `shell_quote`，位置参数前以 `--` 终止选项解析。
pub fn build_rsync_command(params: &RsyncCommandParams) -> Result<String, Reason> {
    validate_task_tag(&params.task_tag)?;
    let peer_user = validate_username("peer", &params.route.peer_username)?;
    if params.route.peer_port == 0 {
        return Err(unsafe_filename("端口不能为 0", "port cannot be 0"));
    }
    validate_absolute_remote_path(&params.source_root, "source root")?;
    validate_absolute_remote_path(&params.target_root, "target root")?;
    validate_absolute_remote_path(&params.target_temp_dir, "target temp directory")?;
    validate_absolute_remote_path(&params.runner_ssh_config_path, "runner ssh config path")?;
    validate_absolute_remote_path(&params.runner_files_from_path, "runner files-from path")?;

    let temp_base = remote_path::file_name(&params.target_temp_dir);
    if !temp_base.starts_with(DIRECT_TEMP_DIR_PREFIX) || !temp_base.contains(&params.task_tag) {
        return Err(unsafe_filename(
            "临时目录名未包含任务标识前缀",
            "temp directory name must carry direct-copy prefix and task tag",
        ));
    }

    let timeout_secs = params.io_timeout_secs.max(1);
    let rsh = format!(
        "ssh -F {} -p {}",
        shell_quote(&params.runner_ssh_config_path),
        params.route.peer_port
    );
    let remote_rsync = format!("env ZT_TASK={} rsync", params.task_tag);

    let mut args: Vec<String> = vec![
        "rsync".to_owned(),
        "-s".to_owned(),
        "-d".to_owned(),
        "--no-implied-dirs".to_owned(),
        "--omit-dir-times".to_owned(),
        "--no-inc-recursive".to_owned(),
        format!("--timeout={timeout_secs}"),
        "--info=progress2".to_owned(),
        "--outbuf=N".to_owned(),
        format!("--out-format={}", shell_quote("__ZT_OUT=%n")),
    ];

    if params.preserve.preserve_mtime {
        args.push("-t".to_owned());
    }
    if params.preserve.preserve_permissions {
        args.push("-p".to_owned());
        args.push("--chmod=ug-s,-t".to_owned());
    }
    match params.pass_mode {
        RsyncPassMode::Normal => {}
        RsyncPassMode::IgnoreExisting => args.push("--ignore-existing".to_owned()),
        RsyncPassMode::IgnoreTimes => args.push("--ignore-times".to_owned()),
    }

    args.push(format!(
        "--partial-dir={}",
        shell_quote(&params.target_temp_dir)
    ));
    args.push(format!(
        "--temp-dir={}",
        shell_quote(&params.target_temp_dir)
    ));
    args.push(format!(
        "--files-from={}",
        shell_quote(&params.runner_files_from_path)
    ));
    args.push("--from0".to_owned());
    args.push(format!("--rsync-path={}", shell_quote(&remote_rsync)));
    args.push("-e".to_owned());
    args.push(shell_quote(&rsh));
    args.push("--".to_owned());

    let src_dir = ensure_trailing_slash(&params.source_root);
    let dst_dir = ensure_trailing_slash(&params.target_root);
    let peer_host = params.route.peer_address.rsync_host();

    match params.route.direction {
        DirectDirection::Push => {
            args.push(shell_quote(&src_dir));
            args.push(shell_quote(&format!("{peer_user}@{peer_host}:{dst_dir}")));
        }
        DirectDirection::Pull => {
            args.push(shell_quote(&format!("{peer_user}@{peer_host}:{src_dir}")));
            args.push(shell_quote(&dst_dir));
        }
    }

    Ok(args.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::direct_copy::address::validate_address;

    fn sample_route(direction: DirectDirection, host: &str) -> DirectRoute {
        DirectRoute {
            direction,
            peer_address: validate_address("peer", host).unwrap(),
            peer_port: 2222,
            peer_username: "ops".to_owned(),
            from_ssh_connection: true,
        }
    }

    #[test]
    fn dangerous_filenames_are_encoded_via_from0_and_paths_are_safely_quoted() {
        let dangerous_names = vec![
            "中文 空格 文件.txt".to_owned(),
            "it's a \"quote\" file.bin".to_owned(),
            "$(touch /tmp/pwned)".to_owned(),
            "`id >/tmp/pwned`".to_owned(),
            "line1\nline2.txt".to_owned(),
            "back\\slash*wild?[a-z].dat".to_owned(),
            "-rf".to_owned(),
            "--delete".to_owned(),
            "a/b/c/deep'$(uname)'.bin".to_owned(),
        ];
        let encoded = encode_files_from_zero(&dangerous_names).expect("valid from0 list");
        let decoded: Vec<&[u8]> = encoded
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(decoded.len(), dangerous_names.len());
        assert_eq!(decoded[4], b"line1\nline2.txt");

        // 含 NUL、绝对路径、.. 路径穿越必须在开始前拒绝
        for invalid in ["bad\0name", "/etc/passwd", "../escape", "a/../../b", ""] {
            let err = encode_files_from_zero(&[invalid.to_owned()]).unwrap_err();
            assert_eq!(err.key(), rk::DIRECT_UNSAFE_FILENAME, "{invalid:?}");
        }

        let tag = "zt_u80_task01";
        let temp_dir = temp_dir_for_task("/data/target's dir/$(nope)", tag).unwrap();
        let cmd = build_rsync_command(&RsyncCommandParams {
            task_tag: tag.to_owned(),
            route: sample_route(DirectDirection::Push, "[2001:db8::9]"),
            source_root: "/srv/src's $(dir)".to_owned(),
            target_root: "/data/target's dir/$(nope)".to_owned(),
            target_temp_dir: temp_dir.clone(),
            runner_ssh_config_path: "/home/ops/.zeeterm-direct-ssh-1".to_owned(),
            runner_files_from_path: "/home/ops/.zeeterm-direct-list-1".to_owned(),
            preserve: RsyncPreserveOptions {
                preserve_mtime: true,
                preserve_permissions: true,
            },
            pass_mode: RsyncPassMode::IgnoreTimes,
            io_timeout_secs: 30,
        })
        .expect("build rsync command");

        // 必须包含关键安全开关，且绝不能出现禁用开关
        for required in [
            "-s",
            "-d",
            "--no-implied-dirs",
            "--omit-dir-times",
            "--no-inc-recursive",
            "--timeout=30",
            "--info=progress2",
            "--outbuf=N",
            "--out-format='__ZT_OUT=%n'",
            "-t",
            "-p",
            "--chmod=ug-s,-t",
            "--ignore-times",
            "--from0",
            "--rsync-path='env ZT_TASK=zt_u80_task01 rsync'",
            "[2001:db8::9]:/data/target'\\''s dir/$(nope)/'",
            " -- ",
        ] {
            assert!(cmd.contains(required), "missing {required} in: {cmd}");
        }
        for forbidden in [
            " -a ",
            "--archive",
            "--delete",
            "--inplace",
            "--append",
            " -l ",
            "--links",
            " -D ",
            "--devices",
            "--specials",
        ] {
            assert!(
                !cmd.contains(forbidden),
                "forbidden flag {forbidden} found in: {cmd}"
            );
        }
        // --partial-dir 与 --temp-dir 指向同一个带任务标识的隐藏绝对目录
        assert!(cmd.contains(&format!("--partial-dir={}", shell_quote(&temp_dir))));
        assert!(cmd.contains(&format!("--temp-dir={}", shell_quote(&temp_dir))));
    }

    #[test]
    fn preserve_permissions_excludes_existing_target_dirs_and_orders_new_dirs_parent_first() {
        let items = vec![
            PlannedSourceItem {
                rel_path: "existing".to_owned(),
                is_dir: true,
            },
            PlannedSourceItem {
                rel_path: "existing/new_sub/deep".to_owned(),
                is_dir: true,
            },
            PlannedSourceItem {
                rel_path: "existing/new_sub".to_owned(),
                is_dir: true,
            },
            PlannedSourceItem {
                rel_path: "existing/file1.txt".to_owned(),
                is_dir: false,
            },
            PlannedSourceItem {
                rel_path: "existing/new_sub/deep/file2.txt".to_owned(),
                is_dir: false,
            },
        ];
        let mut existing = HashSet::new();
        existing.insert("existing".to_owned());

        let filtered = filter_files_from_entries(&items, &existing, true);
        assert!(
            !filtered.contains(&"existing".to_owned()),
            "已有目录绝不能进入列表（否则 -p 会改掉它的 0750 权限）"
        );
        assert_eq!(
            filtered,
            vec![
                "existing/new_sub".to_owned(),
                "existing/new_sub/deep".to_owned(),
                "existing/file1.txt".to_owned(),
                "existing/new_sub/deep/file2.txt".to_owned(),
            ]
        );
    }

    /// H7 真跑脚本：10,000 条含中文、换行、`$()`、反引号、反斜杠、引号、`%`、`-` 开头及八进制边界的路径，
    /// 经生成的分段 `printf '%b'` 脚本交给真实 POSIX `sh` 执行后，读回字节流逐字节完全一致。
    #[test]
    fn h7_real_sh_chunked_printf_b_writes_10000_entries_byte_for_byte() {
        let mut entries = Vec::with_capacity(10_000);
        for i in 0..10_000usize {
            let entry = match i % 10 {
                0 => format!("中文目录/子项_{i:05}/报告 2026.txt"),
                1 => format!("dir_{i:05}/line1\nline2_{i}.bin"),
                2 => format!("dir_{i:05}/$(touch /tmp/never_run_{i}).dat"),
                3 => format!("dir_{i:05}/`echo nope_{i}`/file.log"),
                4 => format!("dir_{i:05}/back\\slash\\077\\file_{i}.txt"),
                5 => format!("dir_{i:05}/it's \"quoted\" %s%b_{i}.cfg"),
                6 => format!("-dash-dir-{i:05}/--option-file.txt"),
                7 => format!("0007_{i:05}/7777_octal_boundary.bin"),
                8 => format!("  leading_and_trailing_spaces_{i:05} / file "),
                _ => format!(
                    "batch_{:02}/shard_{:03}/item_{i:05}.tar.gz",
                    i % 50,
                    i % 200
                ),
            };
            entries.push(entry);
        }
        let expected_raw = encode_files_from_zero(&entries).expect("encode 10000 entries");
        assert!(
            expected_raw.len() > 350_000,
            "10000 条清单应远超旧 xargs 32KB 上限，实际 {} B",
            expected_raw.len()
        );

        let write_block = build_files_from_write_script(&expected_raw);
        assert!(!write_block.contains("xargs"));
        assert!(!write_block.contains("sed "));
        assert_eq!(
            decode_files_from_write_script(&write_block).as_deref(),
            Some(expected_raw.as_slice())
        );

        let Some(tmp) = crate::sftp::direct_copy::real_sh::PosixTempDir::try_new() else {
            return;
        };
        let lst_posix = format!("{}/files_from_10k.lst", tmp.posix_path);
        let full_script = format!(
            "LC_ALL=C\nexport LC_ALL\nlst={}\n{write_block}chmod 600 -- \"$lst\" || exit 94\n",
            shell_quote(&lst_posix),
        );
        let cap = tmp.host().run_sync(&full_script);
        assert_eq!(
            cap.exit_code,
            Some(0),
            "真实 sh 写 1 万条清单失败: exit={:?}, stderr={}",
            cap.exit_code,
            cap.stderr
        );

        // 通过真实 sh 把写入的文件转成无损 hex 读回，逐字节严格核对（含 NUL 与 \n，不受文本换行转换影响）
        let read_back = tmp.host().run_sync(&format!(
            "od -An -tx1 -v -- {} | tr -d ' \\t\\r\\n'",
            shell_quote(&lst_posix),
        ));
        assert_eq!(read_back.exit_code, Some(0));
        let hex = read_back.stdout.trim();
        assert_eq!(hex.len(), expected_raw.len() * 2);
        let mut actual_raw = Vec::with_capacity(expected_raw.len());
        let hb = hex.as_bytes();
        let mut idx = 0;
        while idx + 1 < hb.len() {
            let byte_str = std::str::from_utf8(&hb[idx..idx + 2]).unwrap();
            actual_raw.push(u8::from_str_radix(byte_str, 16).unwrap());
            idx += 2;
        }
        assert_eq!(actual_raw, expected_raw, "1 万条清单读回必须逐字节完全一致");
    }
}
