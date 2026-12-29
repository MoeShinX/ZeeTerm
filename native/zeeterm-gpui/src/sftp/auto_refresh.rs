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
    /// 需要刷新的目录列表（去重；切目录期间当前目录 A 和目标目录 B 都可以记进来，互不覆盖，U79 F3）。
    pub(super) dirty: Vec<String>,
    /// 上一次真正发出自动刷新的时间。
    pub(super) last: Option<Instant>,
    /// 本栏有一笔自动刷新读取还在后台没回来（本地安静刷新不设 `pane.loading`，靠它防重入）。
    pub(super) in_flight: bool,
    /// 测试用：实际发出的自动刷新次数。
    #[cfg(test)]
    pub(super) issued: u32,
}

impl AutoRefresh {
    /// 把 `dir` 标成待刷新（按 `same_dir` 去重；不覆盖另一个目录的待刷新标记）。
    pub(super) fn mark(&mut self, dir: String, same_dir: impl Fn(&str, &str) -> bool) {
        if !self.dirty.iter().any(|existing| same_dir(existing, &dir)) {
            self.dirty.push(dir);
        }
    }

    pub(super) fn is_pending(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// 现在该不该刷新：返回要刷新的目录。
    ///
    /// - 这一栏有任何读取还没回来（`busy`：切换目录、用户刷新、自动刷新在途）：先按住，全部标记留着；
    /// - 结算后清理不再是当前目录的旧标记，只看当前目录有没有待刷新；
    /// - 距上一次自动刷新不到 [`AUTO_REFRESH_INTERVAL`]：先不刷，等心跳。
    pub(super) fn take_due(
        &mut self,
        now: Instant,
        current: &str,
        busy: bool,
        same_dir: impl Fn(&str, &str) -> bool,
    ) -> Option<String> {
        if self.dirty.is_empty() || busy {
            return None;
        }
        if current.is_empty() {
            self.dirty.clear();
            return None;
        }
        self.dirty.retain(|dir| same_dir(dir, current));
        if self.dirty.is_empty() {
            return None;
        }
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < AUTO_REFRESH_INTERVAL)
        {
            return None;
        }
        self.last = Some(now);
        self.dirty.clear();
        Some(current.to_owned())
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

    /// 一个传输完成：目标的上级目录是当前显示目录、或正在切换的目标目录时标成待刷新（U79 F3）。
    pub(super) fn mark_transfer_done(&mut self, direction: Direction, target: &str) {
        let Some((side, parent)) = target_parent(direction, target) else {
            return;
        };
        let same = Self::same_dir_for(side);
        let current = self.pane(side).path.clone();
        let pending = self.pane(side).pending_path.clone();
        if !current.is_empty() && same(&parent, &current) {
            self.auto_state(side).mark(current, same);
        } else if let Some(dest) = pending.filter(|dest| !dest.is_empty() && same(&parent, dest)) {
            self.auto_state(side).mark(dest, same);
        }
    }

    /// 把某一栏当前目录标成待刷新（远端操作做完、但有切换正在读取时用）。
    pub(super) fn mark_current_dirty(&mut self, side: Side) {
        let current = self.pane(side).path.clone();
        if !current.is_empty() {
            let same = Self::same_dir_for(side);
            self.auto_state(side).mark(current, same);
        }
    }

    /// 到点了就发出自动刷新；返回有没有发。
    pub(super) fn flush_auto_refresh(&mut self, side: Side, cx: &mut Context<Self>) -> bool {
        let current = self.pane(side).path.clone();
        // 这一栏有任何读取还在路上（换目录、用户刷新、自动刷新自己），先按住不抢序号（U79 F3）。
        let busy = self.pane(side).loading || self.auto_state(side).in_flight;
        let same = Self::same_dir_for(side);
        let Some(dir) = self
            .auto_state(side)
            .take_due(Instant::now(), &current, busy, same)
        else {
            return false;
        };
        #[cfg(test)]
        {
            self.auto_state(side).issued += 1;
        }
        match side {
            Side::Remote => {
                if !self.fixture && self.channel.is_some() {
                    self.remote_auto.in_flight = true;
                }
                self.navigate_remote(&dir, NavMode::Auto, None, cx);
            }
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
        self.local_auto.in_flight = true;
        let sender = self.sender.clone();
        let requested = dir.clone();
        if request_listing(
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
        )
        .is_err()
        {
            self.local_auto.in_flight = false;
        }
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
            auto.mark("/srv/a".to_owned(), same_remote_dir);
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
        auto.mark("/srv/a".to_owned(), same_remote_dir);
        assert_eq!(auto.take_due(now, "/srv/a", true, same_remote_dir), None);
        assert!(auto.is_pending(), "切换期间留着");
        // 切换失败、还在 A：补刷新。
        assert_eq!(
            auto.take_due(now, "/srv/a", false, same_remote_dir),
            Some("/srv/a".to_owned())
        );
        // 切换成功到 B：A 的标记作废。
        auto.mark("/srv/a".to_owned(), same_remote_dir);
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
