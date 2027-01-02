//! 数据目录放在网络共享上时的提醒（只在主窗口提一次）。
//!
//! 主机库是 SQLite，用 WAL 模式；WAL 靠共享内存协调读写，不支持网络文件系统，放在 NAS 上可能打不开或损坏。
//! 免安装版的数据就在程序旁边，整个文件夹放到 NAS 上、几台电脑一起用的情况最常见。这里只提醒，不拦着用，
//! 也不动任何数据。只判断 Windows 的 UNC 路径和映射的网络盘，其他平台不提醒。

use std::path::Path;

/// 提醒过的标记，放在数据目录里：换了数据目录会重新判断。
const MARKER_NAME: &str = "network-dir.seen";

/// 提醒的文案。
#[derive(Clone, Copy, Debug)]
pub(crate) enum NetworkDirMsg {
    Title,
    Body,
}

impl crate::i18n::Msg for NetworkDirMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::Title => "数据目录在网络共享上",
            Self::Body => {
                "ZeeTerm 的数据库不支持放在 NAS 或网络盘上使用，可能打不开或损坏；已保存的密码也只能在保存它的那台电脑上解开。建议每台电脑都把数据目录放在本机磁盘，再用「同步与备份」里的 WebDAV 共享配置。"
            }
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::Title => "The data folder is on a network share",
            Self::Body => {
                "ZeeTerm's database does not support being used from a NAS or a network drive; it may fail to open or become damaged. Saved passwords can also only be decrypted on the computer that saved them. Keep the data folder on a local disk on each computer, and share your configuration through WebDAV in Sync & Backup."
            }
        }
    }
}

/// 这次启动要不要提醒；要的话顺手记下已经提醒过。会碰磁盘，在后台线程调用。
pub(crate) fn take_notice(data_dir: &Path) -> bool {
    take_notice_if(data_dir, is_on_network)
}

fn take_notice_if(data_dir: &Path, on_network: impl FnOnce(&Path) -> bool) -> bool {
    let marker = data_dir.join(MARKER_NAME);
    if marker.exists() || !on_network(data_dir) {
        return false;
    }
    // 写不进去只记一条日志：下次启动会再提醒一次，不影响别的。
    if let Err(err) = std::fs::write(&marker, "") {
        tracing::warn!("没能写网络目录提醒的标记：{err}");
    }
    true
}

#[cfg(not(windows))]
fn is_on_network(_dir: &Path) -> bool {
    false
}

/// 除了路径本身，再看它解析后的真实位置：本机目录可能是指向共享的链接，`subst` 的盘符也可能指向共享。
#[cfg(windows)]
fn is_on_network(dir: &Path) -> bool {
    is_network_path(dir, drive_is_remote)
        || std::fs::canonicalize(dir).is_ok_and(|real| is_network_path(&real, drive_is_remote))
}

/// UNC 路径（`\\server\share`，含 `\\?\UNC\` 写法），或者盘符是映射的网络盘。
#[cfg(windows)]
fn is_network_path(path: &Path, drive_is_remote: impl Fn(u8) -> bool) -> bool {
    use std::path::{Component, Prefix};

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => drive_is_remote(letter),
        _ => false,
    }
}

#[cfg(windows)]
fn drive_is_remote(letter: u8) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;

    /// `DRIVE_REMOTE`（winbase.h）。
    const DRIVE_REMOTE: u32 = 4;
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: `root` 以 0 结尾，调用期间一直活着。
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn unc_paths_and_mapped_drives_count_as_network() {
        // 假定 Z: 是映射的网络盘，别的盘符都在本机。
        let check = |path: &str| is_network_path(Path::new(path), |letter| letter == b'Z');
        for path in [
            r"\\nas\tools\ZeeTerm\data",
            "//nas/tools/ZeeTerm/data",
            r"\\?\UNC\nas\tools\ZeeTerm\data",
            r"Z:\ZeeTerm\data",
            r"\\?\Z:\ZeeTerm\data",
        ] {
            assert!(check(path), "{path} 应该算网络目录");
        }
        for path in [
            r"C:\ZeeTerm\data",
            r"\\?\C:\ZeeTerm\data",
            r"ZeeTerm\data",
            r"\ZeeTerm\data",
        ] {
            assert!(!check(path), "{path} 不该算网络目录");
        }
    }

    #[test]
    fn a_network_directory_is_mentioned_only_once() {
        let dir = tempfile::tempdir().expect("临时目录");
        assert!(take_notice_if(dir.path(), |_| true), "第一次要提醒");
        assert!(!take_notice_if(dir.path(), |_| true), "提醒过就不再提");
    }

    #[test]
    fn a_local_directory_is_never_mentioned_and_gets_no_marker() {
        let dir = tempfile::tempdir().expect("临时目录");
        assert!(!take_notice_if(dir.path(), |_| false));
        assert!(!dir.path().join(MARKER_NAME).exists());
        // 以后挪到网络共享上仍然会提醒。
        assert!(take_notice_if(dir.path(), |_| true));
    }
}
