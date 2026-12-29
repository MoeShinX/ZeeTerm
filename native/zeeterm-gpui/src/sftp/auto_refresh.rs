//! 传输 / 远端操作完成后的自动刷新（U79 S2）。
//!
//! - **用户的切换优先**：用户点进别的目录、读取还没回来时，自动刷新既不取新序号，也不动 `pending_path`，
//!   只把原目录记成「待刷新」。切换成功：新目录本来就是刚读的，待刷新的旧目录作废；切换失败、还留在原目录：
//!   补一次刷新。
//! - **合并刷新**：任务完成只把目录标成「待刷新」。第一次马上刷，之后最多每秒一次；停下来以后由 100ms 心跳
//!   补上最后一次，最后传完的文件一定看得见。
//! - **只在需要时刷新**：完成的目标的上级目录就是当前显示的目录才标记；远端比较路径区分大小写。
//! - 自动刷新走 [`NavMode::Auto`]：不改滚动位置和选中项，不盖掉状态栏里的「上传完成 / 失败」。

use std::time::{Duration, Instant};

use gpui_kit::*;
use zeeterm_core::sftp::path::normalize;
use zeeterm_core::sftp::transfer::Direction;

use super::local_listing::{LocalRequest, request_listing};
use super::menu::Side;
use super::model::{NavMode, remote_parent};
use super::{SftpDemo, SftpEvent};

/// 两次自动刷新之间至少隔多久。
pub(super) const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// 一栏的「待刷新」状态。
#[derive(Debug, Default)]
pub(super) struct AutoRefresh {
    /// 需要刷新的目录（标记时的当前目录）。
    pub(super) dirty: Option<String>,
    /// 上一次真正发出自动刷新的时间。
    pub(super) last: Option<Instant>,
}

impl AutoRefresh {
    /// 把 `dir` 标成待刷新（同一目录重复标记只算一次）。
    pub(super) fn mark(&mut self, dir: String) {
        self.dirty = Some(dir);
    }

    pub(super) fn is_pending(&self) -> bool {
        self.dirty.is_some()
    }

    /// 现在该不该刷新：返回要刷新的目录。
    ///
    /// - 有用户切换在读取（`switching`）：先不刷，标记留着；
    /// - 标记的目录已经不是当前目录（切换成功了）：标记作废；
    /// - 距上一次自动刷新不到 [`AUTO_REFRESH_INTERVAL`]：先不刷，等心跳。
    pub(super) fn take_due(
        &mut self,
        now: Instant,
        current: &str,
        switching: bool,
        same_dir: impl Fn(&str, &str) -> bool,
    ) -> Option<String> {
        let dir = self.dirty.as_deref()?;
        if switching {
            return None;
        }
        if current.is_empty() || !same_dir(dir, current) {
            self.dirty = None;
            return None;
        }
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < AUTO_REFRESH_INTERVAL)
        {
            return None;
        }
        self.last = Some(now);
        self.dirty.take()
    }
}

/// 远端目录比较：规范化后逐字节比较（区分大小写）。
pub(super) fn same_remote_dir(a: &str, b: &str) -> bool {
    normalize(a) == normalize(b)
}

/// 本地目录比较：统一分隔符、去掉末尾分隔符；Windows 上不区分大小写。
pub(super) fn same_local_dir(a: &str, b: &str) -> bool {
    fn key(path: &str) -> String {
        let unified = if cfg!(windows) {
            path.replace('/', "\\")
        } else {
            path.to_owned()
        };
        let sep = if cfg!(windows) { '\\' } else { '/' };
        let trimmed = unified.trim_end_matches(sep);
        let trimmed = if trimmed.is_empty() {
            unified.as_str()
        } else {
            trimmed
        };
        if cfg!(windows) {
            trimmed.to_lowercase()
        } else {
            trimmed.to_owned()
        }
    }
    key(a) == key(b)
}

/// 完成的目标落在哪一栏、上级目录是什么。
pub(super) fn target_parent(direction: Direction, target: &str) -> Option<(Side, String)> {
    if target.is_empty() {
        return None;
    }
    match direction {
        Direction::Upload | Direction::RemoteCopy => {
            Some((Side::Remote, remote_parent(&normalize(target))))
        }
        Direction::Download | Direction::LocalCopy => std::path::Path::new(target)
            .parent()
            .map(|parent| (Side::Local, parent.display().to_string())),
    }
}

impl SftpDemo {
    fn auto_state(&mut self, side: Side) -> &mut AutoRefresh {
        match side {
            Side::Remote => &mut self.remote_auto,
            Side::Local => &mut self.local_auto,
        }
    }

    fn same_dir_for(side: Side) -> fn(&str, &str) -> bool {
        match side {
            Side::Remote => same_remote_dir,
            Side::Local => same_local_dir,
        }
    }

    /// 一个传输完成：目标的上级目录正好是当前显示的目录才标成待刷新。
    pub(super) fn mark_transfer_done(&mut self, direction: Direction, target: &str) {
        let Some((side, parent)) = target_parent(direction, target) else {
            return;
        };
        let current = self.pane(side).path.clone();
        if !current.is_empty() && Self::same_dir_for(side)(&parent, &current) {
            self.auto_state(side).mark(current);
        }
    }

    /// 把某一栏当前目录标成待刷新（远端操作做完、但有切换正在读取时用）。
    pub(super) fn mark_current_dirty(&mut self, side: Side) {
        let current = self.pane(side).path.clone();
        if !current.is_empty() {
            self.auto_state(side).mark(current);
        }
    }

    /// 到点了就发出自动刷新；返回有没有发。
    pub(super) fn flush_auto_refresh(&mut self, side: Side, cx: &mut Context<Self>) -> bool {
        let current = self.pane(side).path.clone();
        let switching = self.pane(side).is_switching_dir();
        let same = Self::same_dir_for(side);
        let Some(dir) = self
            .auto_state(side)
            .take_due(Instant::now(), &current, switching, same)
        else {
            return false;
        };
        #[cfg(test)]
        {
            self.auto_refresh_issued[match side {
                Side::Remote => 0,
                Side::Local => 1,
            }] += 1;
        }
        match side {
            Side::Remote => self.navigate_remote(&dir, NavMode::Auto, None, cx),
            Side::Local => self.reload_local_quiet(dir),
        }
        true
    }

    /// 心跳里调用：两栏有待刷新的就试一次。
    pub(super) fn tick_auto_refresh(&mut self, cx: &mut Context<Self>) -> bool {
        let mut issued = false;
        for side in [Side::Remote, Side::Local] {
            if self.auto_state(side).is_pending() && self.flush_auto_refresh(side, cx) {
                issued = true;
            }
        }
        issued
    }

    /// 本地栏的安静刷新：后台读，回到界面时不改状态栏（见 [`NavMode::Auto`]）。
    fn reload_local_quiet(&mut self, dir: String) {
        let sender = self.sender.clone();
        let requested = dir.clone();
        let _ = request_listing(
            &self.local_lister,
            &self.local_gate,
            LocalRequest::Dir(dir),
            move |reply| {
                let _ = sender.send(SftpEvent::LocalListed {
                    reply,
                    requested,
                    mode: NavMode::Auto,
                    notice: None,
                    initial: false,
                });
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{AutoRefresh, same_local_dir, same_remote_dir, target_parent};
    use crate::sftp::menu::Side;
    use zeeterm_core::sftp::transfer::Direction;

    #[test]
    fn a_hundred_completions_refresh_once_now_and_once_at_the_end() {
        let mut auto = AutoRefresh::default();
        let start = Instant::now();
        let mut issued = 0;
        for i in 0..100u64 {
            auto.mark("/srv/a".to_owned());
            let now = start + Duration::from_millis(i * 5);
            if auto
                .take_due(now, "/srv/a", false, same_remote_dir)
                .is_some()
            {
                issued += 1;
            }
        }
        assert_eq!(issued, 1, "第一次马上刷，之后一秒内都合并");
        assert!(auto.is_pending(), "最后传完的文件还等着补刷新");
        // 停下来以后，心跳到点补上最后一次。
        let later = start + Duration::from_millis(1_600);
        assert_eq!(
            auto.take_due(later, "/srv/a", false, same_remote_dir),
            Some("/srv/a".to_owned())
        );
        assert!(!auto.is_pending());
        assert_eq!(auto.take_due(later, "/srv/a", false, same_remote_dir), None);
    }

    #[test]
    fn a_pending_user_switch_holds_the_refresh_and_success_drops_it() {
        let mut auto = AutoRefresh::default();
        let now = Instant::now();
        auto.mark("/srv/a".to_owned());
        assert_eq!(auto.take_due(now, "/srv/a", true, same_remote_dir), None);
        assert!(auto.is_pending(), "切换期间留着");
        // 切换失败、还在 A：补刷新。
        assert_eq!(
            auto.take_due(now, "/srv/a", false, same_remote_dir),
            Some("/srv/a".to_owned())
        );
        // 切换成功到 B：A 的标记作废。
        auto.mark("/srv/a".to_owned());
        assert_eq!(
            auto.take_due(
                now + Duration::from_secs(2),
                "/srv/b",
                false,
                same_remote_dir
            ),
            None
        );
        assert!(!auto.is_pending());
    }

    #[test]
    fn remote_paths_are_case_sensitive_and_local_paths_follow_the_platform() {
        assert!(same_remote_dir("/srv/a/", "/srv/a"));
        assert!(!same_remote_dir("/srv/A", "/srv/a"));
        if cfg!(windows) {
            assert!(same_local_dir(r"C:\Data\Out\", r"c:\data\out"));
            assert!(same_local_dir("C:/Data/Out", r"C:\Data\Out"));
        } else {
            assert!(same_local_dir("/home/u/out/", "/home/u/out"));
            assert!(!same_local_dir("/home/u/Out", "/home/u/out"));
        }
    }

    #[test]
    fn the_parent_of_a_finished_target_picks_the_right_pane() {
        assert_eq!(
            target_parent(Direction::Upload, "/srv/a/new.bin"),
            Some((Side::Remote, "/srv/a".to_owned()))
        );
        assert_eq!(
            target_parent(Direction::RemoteCopy, "/x.bin"),
            Some((Side::Remote, "/".to_owned()))
        );
        let local = std::env::temp_dir().join("out").join("file.bin");
        let (side, parent) =
            target_parent(Direction::Download, &local.display().to_string()).expect("本地");
        assert_eq!(side, Side::Local);
        assert!(same_local_dir(
            &parent,
            &std::env::temp_dir().join("out").display().to_string()
        ));
        assert_eq!(target_parent(Direction::Download, ""), None);
    }
}
