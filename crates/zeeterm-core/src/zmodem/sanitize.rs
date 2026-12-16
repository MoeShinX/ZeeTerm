//! ZMODEM 下载文件路径净化与冲突避让。
//!
//! 远端传来的文件名完全不可信（可能带 `../`、绝对路径、Windows 保留设备名或非法字符）：
//! - 只取最后一段文件名；
//! - 复用 `sftp::edit::sanitize_local_name` 清理非法字符和 Windows 保留名；
//! - 目的文件已存在时自动追加 `(1)`、`(2)`…，不静默覆盖用户已有文件；
//! - 传输期间先写 `.zeeterm-part` 临时文件，校验完成再原子改名落盘。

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

/// 在 `dir` 里挑一个不与已有文件碰撞的最终路径，以及同目录的 `.zeeterm-part` 临时路径。
pub fn resolve_download_paths(
    dir: &Path,
    raw_name: &str,
) -> Result<(PathBuf, PathBuf), ZmodemError> {
    if !dir.is_dir() {
        return Err(ZmodemError::InvalidDirectory);
    }
    let name = safe_filename(raw_name);
    let final_path = unique_path_in_dir(dir, &name);
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let part_name = format!(".{name}.{seq}.zeeterm-part");
    let part_path = dir.join(part_name);
    Ok((final_path, part_path))
}

/// 当目的目录里已有同名文件时，生成 `name (1).ext` / `name (2).ext`…；
/// 如果连 `10_000` 个都存在，附加全局递增序号保证不冲突。
fn unique_path_in_dir(dir: &Path, name: &str) -> PathBuf {
    let direct = dir.join(name);
    if !direct.exists() {
        return direct;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], Some(&name[dot..])),
        _ => (name, None),
    };
    for idx in 1..=10_000u32 {
        let candidate_name = match ext {
            Some(ext) => format!("{stem} ({idx}){ext}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate = dir.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let fallback = match ext {
        Some(ext) => format!("{stem} ({seq}){ext}"),
        None => format!("{stem} ({seq})"),
    };
    dir.join(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn unique_path_avoids_overwriting_existing_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("report.txt"), b"v0").expect("seed");
        let (final_path, part_path) =
            resolve_download_paths(dir.path(), "../sub/report.txt").expect("resolve");
        assert_eq!(final_path, dir.path().join("report (1).txt"));
        assert_eq!(part_path.parent(), Some(dir.path()));
        let part_name = part_path.file_name().and_then(|n| n.to_str());
        assert!(part_name.is_some_and(|n| n.ends_with(".zeeterm-part")));
    }
}
