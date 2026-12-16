//! ZMODEM 下载文件路径净化、磁盘空间探测与不覆盖落盘。
//!
//! 远端传来的文件名完全不可信（可能带 `../`、绝对路径、Windows 保留设备名、双向控制字符或非法字符）：
//! - 只取最后一段文件名；
//! - 剥离 Unicode 双向控制字符，复用 `sftp::edit::sanitize_local_name` 清理非法字符和 Windows 保留名；
//! - 传输期间以 `create_new` 独占创建 `.zeeterm-part` 临时文件；
//! - 最终落盘使用不替换已有文件的原子链接（`hard_link` 后删临时文件；文件系统不支持硬链接时退回 `create_new` 独占占位后复制），
//!   目的文件已存在时顺延 `(1)`、`(2)`…，绝不覆盖已有文件。

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::sftp::edit::sanitize_local_name;

use super::ZmodemError;

static PART_SEQ: AtomicU64 = AtomicU64::new(1);

/// 判断字符是否为 Unicode 双向控制字符（可用于欺骗扩展名展示，如 RLO U+202E）。
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// 把远端文件名净化为单层安全文件名（不含任何目录分隔符和双向控制字符）。
pub fn safe_filename(raw_name: &str) -> String {
    let base = raw_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw_name)
        .trim();
    let stripped: String = base.chars().filter(|&c| !is_bidi_control(c)).collect();
    let cleaned = sanitize_local_name(stripped.trim());
    if cleaned.is_empty()
        || cleaned == "."
        || cleaned == ".."
        || (cleaned == "_"
            && (stripped.trim().is_empty() || stripped.trim() == "." || stripped.trim() == ".."))
    {
        "zmodem_file".to_owned()
    } else {
        cleaned
    }
}

/// 在 `dir` 里独占创建一个 `.zeeterm-part` 临时文件，返回 `(净化后的安全文件名, 临时文件路径, 文件句柄)`。
pub fn create_part_file(dir: &Path, raw_name: &str) -> Result<(String, PathBuf, File), ZmodemError> {
    if !dir.is_dir() {
        return Err(ZmodemError::InvalidDirectory);
    }
    let name = safe_filename(raw_name);
    let pid = std::process::id();
    for _ in 0..1024 {
        let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        let part_name = format!(".{name}.{pid}.{seq}.zeeterm-part");
        let part_path = dir.join(part_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part_path)
        {
            Ok(file) => return Ok((name, part_path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(ZmodemError::LocalWriteFailed {
                    name,
                    detail: err.to_string(),
                });
            }
        }
    }
    Err(ZmodemError::LocalWriteFailed {
        name,
        detail: "exhausted unique temporary file names".to_owned(),
    })
}

/// 将已写完并关闭的 `part_path` 以**不覆盖任何已有文件**的方式落盘到 `dir` 下。
///
/// 优先用 `std::fs::hard_link`（POSIX `link` / Windows `CreateHardLinkW` 均在目标已存在时原子返回
/// `AlreadyExists`，绝不替换），成功后删掉 `part_path`；如果所在文件系统不支持硬链接（如 FAT32/exFAT），
/// 则退回用 `OpenOptions::create_new(true)` 原子占位再复制内容并删临时文件。
pub fn finalize_no_overwrite(dir: &Path, safe_name: &str, part_path: &Path) -> io::Result<PathBuf> {
    let (stem, ext) = match safe_name.rfind('.') {
        Some(dot) if dot > 0 => (&safe_name[..dot], Some(&safe_name[dot..])),
        _ => (safe_name, None),
    };

    let candidate_for = |idx: Option<u64>| -> PathBuf {
        match (idx, ext) {
            (None, _) => dir.join(safe_name),
            (Some(n), Some(ext)) => dir.join(format!("{stem} ({n}){ext}")),
            (Some(n), None) => dir.join(format!("{stem} ({n})")),
        }
    };

    let mut hard_link_supported = true;
    for attempt in 0..=10_000u64 {
        let idx = if attempt == 0 { None } else { Some(attempt) };
        let candidate = candidate_for(idx);
        if hard_link_supported {
            match std::fs::hard_link(part_path, &candidate) {
                Ok(()) => {
                    let _ = std::fs::remove_file(part_path);
                    return Ok(candidate);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) if is_hard_link_unsupported(&err) => {
                    hard_link_supported = false;
                }
                Err(err) => return Err(err),
            }
        }
        // 文件系统不支持硬链接：用 create_new 原子占位，绝不覆盖已有目标。
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut dst) => {
                let mut src = File::open(part_path)?;
                if let Err(err) = io::copy(&mut src, &mut dst).and_then(|_| dst.sync_all()) {
                    drop(dst);
                    let _ = std::fs::remove_file(&candidate);
                    return Err(err);
                }
                drop(src);
                drop(dst);
                let _ = std::fs::remove_file(part_path);
                return Ok(candidate);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }

    // 极端情况（同名文件超过 10000 个）：用全局递增序号做最后一次不覆盖尝试。
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let fallback = candidate_for(Some(10_000 + seq));
    if hard_link_supported && std::fs::hard_link(part_path, &fallback).is_ok() {
        let _ = std::fs::remove_file(part_path);
        return Ok(fallback);
    }
    let mut dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&fallback)?;
    let mut src = File::open(part_path)?;
    if let Err(err) = io::copy(&mut src, &mut dst).and_then(|_| dst.sync_all()) {
        drop(dst);
        let _ = std::fs::remove_file(&fallback);
        return Err(err);
    }
    drop(src);
    drop(dst);
    let _ = std::fs::remove_file(part_path);
    Ok(fallback)
}

fn is_hard_link_unsupported(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_INVALID_FUNCTION(1), ERROR_NOT_SUPPORTED(50), ERROR_NOT_SAME_DEVICE(17)
        matches!(err.raw_os_error(), Some(1 | 17 | 50))
    }
    #[cfg(unix)]
    {
        matches!(
            err.raw_os_error(),
            Some(libc::EOPNOTSUPP | libc::EXDEV | libc::EMLINK | libc::EPERM | libc::ENOSYS)
        )
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = err;
        false
    }
}

/// 查询 `dir` 所在磁盘当前可用的剩余空间（字节）；查询失败时返回 `None`，不报错。
#[cfg(windows)]
pub fn available_disk_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_bytes_available: u64 = 0;
    // SAFETY: `wide` 以 0 结尾且在调用期间有效，`free_bytes_available` 指向有效可写内存。
    let res = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_bytes_available),
            None,
            None,
        )
    };
    res.ok().map(|()| free_bytes_available)
}

/// 查询 `dir` 所在磁盘当前可用的剩余空间（字节）；查询失败时返回 `None`，不报错。
#[cfg(unix)]
pub fn available_disk_space(dir: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` 是以 0 结尾的路径，`stat` 是有效对齐的 `statvfs` 结构体。
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    #[allow(clippy::unnecessary_cast)]
    (stat.f_bavail as u64).checked_mul(frsize)
}

#[cfg(not(any(windows, unix)))]
pub fn available_disk_space(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn strips_traversal_and_sanitizes_reserved_names() {
        assert_eq!(safe_filename("../../etc/passwd"), "passwd");
        assert_eq!(safe_filename(r"C:\Windows\System32\evil.exe"), "evil.exe");
        assert_eq!(safe_filename(""), "zmodem_file");
        assert_eq!(safe_filename(".."), "zmodem_file");
        if cfg!(windows) {
            assert_eq!(safe_filename("CON.txt"), "_CON.txt");
            assert_eq!(safe_filename("a<b>c:d?.txt"), "a_b_c_d_.txt");
        }
        // Unicode 双向控制字符（如 RLO U+202E、LRI/PDI 等）必须剥离。
        assert_eq!(safe_filename("photo\u{202e}gpj.exe"), "photogpj.exe");
        assert_eq!(
            safe_filename("\u{2066}doc\u{2069}\u{200e}\u{200f}\u{061c}.txt"),
            "doc.txt"
        );
        assert_eq!(safe_filename("\u{202e}"), "zmodem_file");
    }

    #[test]
    fn finalize_never_overwrites_file_created_after_transfer_starts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (safe_name, part_path, mut file) =
            create_part_file(dir.path(), "../sub/report.txt").expect("part");
        assert_eq!(safe_name, "report.txt");
        file.write_all(b"new-download").expect("write part");
        drop(file);

        // 模拟传输开始之后、落盘之前，另一个窗格或外部程序创建了同名文件。
        std::fs::write(dir.path().join("report.txt"), b"existing-do-not-overwrite").expect("seed");

        let final_path =
            finalize_no_overwrite(dir.path(), &safe_name, &part_path).expect("finalize");
        assert_eq!(final_path, dir.path().join("report (1).txt"));
        assert!(!part_path.exists(), "临时文件应在落盘后被清理");
        assert_eq!(
            std::fs::read(dir.path().join("report.txt")).expect("orig"),
            b"existing-do-not-overwrite"
        );
        assert_eq!(
            std::fs::read(&final_path).expect("final"),
            b"new-download"
        );
    }

    #[test]
    fn available_disk_space_returns_some_on_valid_tempdir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let free = available_disk_space(dir.path());
        assert!(free.is_some_and(|bytes| bytes > 0), "got {free:?}");
    }
}
