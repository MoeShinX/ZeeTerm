//! U79 S2：传完自动刷新不能打断用户正在切换的目录，并且要合并刷新、不盖掉完成提示。
//!
//! 和 `queue_resize_tests` 一样真的建出文件视图（主机 7 不存在，不连任何服务器）；远端栏用夹具模式
//! （`fixture = true`，换目录当场换上假列表），本地栏用真实的后台读取。没设 `ZEETERM_DATA_DIR` 就跳过。
//! 不写 `use super::*`：父模块 glob 进来的 `gpui_kit::test` 会盖掉内置的 `#[test]`。

use ::gpui::{TestAppContext, WindowHandle};
use zeeterm_core::sftp::transfer::{Direction, ProgressReport, TransferEvent, TransferState};

use super::SftpDemo;
use crate::settings_store::AppSettings;

struct Harness {
    window: WindowHandle<SftpDemo>,
}

impl Harness {
    fn open(cx: &mut TestAppContext) -> Option<Self> {
        if std::env::var_os("ZEETERM_DATA_DIR").is_none() {
            eprintln!("跳过自动刷新的窗口测试：需要 ZEETERM_DATA_DIR 指向独立数据目录");
            return None;
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let window = cx.add_window(|window, cx| SftpDemo::new_embedded(window, cx, 7, None, true));
        Some(Self { window })
    }

    fn with<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut SftpDemo, &mut ::gpui::Window, &mut ::gpui::Context<SftpDemo>) -> R,
    ) -> R {
        self.window
            .update(cx, |view, window, cx| f(view, window, cx))
            .expect("view")
    }
}

fn row(id: u64, direction: Direction, target: &str) -> super::TransferRow {
    let name = target
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_owned();
    super::TransferRow::new(
        id,
        name,
        direction,
        None,
        format!("src-{id}"),
        target.to_owned(),
    )
}

fn done(id: u64, direction: Direction) -> super::SftpEvent {
    super::SftpEvent::Transfer {
        generation: 0,
        event: TransferEvent::Finished(ProgressReport {
            id,
            direction,
            state: TransferState::Done,
            total_files: 1,
            done_files: 1,
            skipped_files: 0,
            skipped_bytes: 0,
            total_bytes: 3,
            done_bytes: 3,
            speed_bps: 0,
            eta_secs: None,
            current: None,
            landed_target: None,
            notes: Vec::new(),
        }),
    }
}

/// A → B 还没读回来时，A 里的上传完成：不能刷新 A，切换仍然指向 B。
#[gpui::test]
fn an_upload_finishing_during_a_remote_switch_keeps_the_switch(cx: &mut TestAppContext) {
    let Some(h) = Harness::open(cx) else {
        return;
    };
    h.with(cx, |view, window, cx| {
        view.fixture = true;
        view.remote.path = "/srv/a".to_owned();
        view.remote.loading = true;
        view.remote.pending_path = Some("/srv/b".to_owned());
        view.transfers
            .push(row(11, Direction::Upload, "/srv/a/new.bin"));
        view.apply(done(11, Direction::Upload), window, cx);
        assert_eq!(view.remote.path, "/srv/a", "还没切过去");
        assert_eq!(
            view.remote.pending_path.as_deref(),
            Some("/srv/b"),
            "用户点的那次切换不能被自动刷新顶掉"
        );
        assert!(view.remote.loading);
    });
}

/// 本地栏 A → B 还没读回来时，A 里的下载完成：用户那次读取的序号仍是最新的。
#[gpui::test]
fn a_download_finishing_during_a_local_switch_keeps_the_users_request(cx: &mut TestAppContext) {
    let Some(h) = Harness::open(cx) else {
        return;
    };
    let root = std::env::temp_dir().join(format!("zeeterm-u79-s2-{}", std::process::id()));
    let dir_a = root.join("a");
    let dir_b = root.join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let a = dir_a.display().to_string();
    let b = dir_b.display().to_string();
    let target = dir_a.join("got.bin").display().to_string();
    h.with(cx, |view, window, cx| {
        view.local.path = a.clone();
        let user_seq = view.local_gate.next();
        view.local.loading = true;
        view.local.pending_path = Some(b.clone());
        view.transfers.push(row(21, Direction::Download, &target));
        view.apply(done(21, Direction::Download), window, cx);
        assert!(
            view.local_gate.is_latest(user_seq),
            "自动刷新不能取新序号，否则用户切换到 B 的结果会被当成过期丢掉"
        );
        assert_eq!(view.local.pending_path.as_deref(), Some(b.as_str()));
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// 远端切换失败、还留在 A：切换期间按住的自动刷新补一次；切换成功到 B：A 的标记作废。
#[gpui::test]
fn a_failed_remote_switch_refreshes_once_and_a_successful_one_does_not(cx: &mut TestAppContext) {
    let Some(h) = Harness::open(cx) else {
        return;
    };
    for succeed in [false, true] {
        h.with(cx, |view, window, cx| {
            view.fixture = true;
            view.auto_refresh_issued = [0; 2];
            view.remote_auto = super::auto_refresh::AutoRefresh::default();
            view.remote.path = "/srv/a".to_owned();
            let seq = view.listing.next();
            view.remote.loading = true;
            view.remote.pending_path = Some("/srv/b".to_owned());
            let id = if succeed { 32 } else { 31 };
            view.transfers
                .push(row(id, Direction::Upload, &format!("/srv/a/f{id}.bin")));
            view.apply(done(id, Direction::Upload), window, cx);
            assert_eq!(view.auto_refresh_issued[0], 0, "切换期间不刷新");
            if succeed {
                view.apply(
                    super::SftpEvent::Listed {
                        seq,
                        path: "/srv/b".to_owned(),
                        entries: Vec::new(),
                        mode: super::model::NavMode::Visit,
                        notice: None,
                    },
                    window,
                    cx,
                );
                assert_eq!(view.remote.path, "/srv/b");
                assert!(view.tick_auto_refresh(cx) || view.auto_refresh_issued[0] == 0);
                assert_eq!(
                    view.auto_refresh_issued[0], 0,
                    "切换成功：新目录刚读过，不再刷新"
                );
                assert!(!view.remote_auto.is_pending());
            } else {
                view.apply(
                    super::SftpEvent::ListFailed {
                        seq,
                        path: "/srv/b".to_owned(),
                        mode: super::model::NavMode::Visit,
                        message: "Permission denied".to_owned(),
                        disconnected: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(view.remote.path, "/srv/a");
                assert!(view.remote.pending_path.is_none());
                assert_eq!(view.auto_refresh_issued[0], 1, "切换失败：补一次刷新");
            }
        });
    }
}

/// 连续完成 100 个上传：第一次马上刷，其余合并；停下来以后补上最后一次；状态栏一直是完成提示。
#[gpui::test]
fn a_hundred_finished_uploads_refresh_rarely_and_keep_the_done_notice(cx: &mut TestAppContext) {
    let Some(h) = Harness::open(cx) else {
        return;
    };
    h.with(cx, |view, window, cx| {
        view.fixture = true;
        view.remote.path = "/srv/a".to_owned();
        view.remote.loading = false;
        view.remote.pending_path = None;
        for i in 0..100u64 {
            let id = 1_000 + i;
            view.transfers
                .push(row(id, Direction::Upload, &format!("/srv/a/f{i}.bin")));
            view.apply(done(id, Direction::Upload), window, cx);
        }
        assert_eq!(view.auto_refresh_issued[0], 1, "一秒内只刷一次");
        assert!(view.remote_auto.is_pending(), "最后传完的还等着补刷新");
        assert!(
            view.status.contains("f99.bin"),
            "自动刷新不能盖掉完成提示：{}",
            view.status
        );
        // 时间到了：心跳补上最后一次。
        view.remote_auto.last =
            Some(std::time::Instant::now() - super::auto_refresh::AUTO_REFRESH_INTERVAL * 2);
        assert!(view.tick_auto_refresh(cx));
        assert_eq!(view.auto_refresh_issued[0], 2);
        assert!(!view.remote_auto.is_pending());
        assert!(view.status.contains("f99.bin"), "{}", view.status);
        // 不在当前目录的完成不触发刷新。
        view.transfers
            .push(row(2_000, Direction::Upload, "/srv/other/x.bin"));
        view.apply(done(2_000, Direction::Upload), window, cx);
        assert!(!view.remote_auto.is_pending());
        // 远端比较区分大小写。
        view.transfers
            .push(row(2_001, Direction::Upload, "/srv/A/x.bin"));
        view.apply(done(2_001, Direction::Upload), window, cx);
        assert!(!view.remote_auto.is_pending());
    });
}

/// 本地栏切换失败补刷新、切换成功不刷新。
#[gpui::test]
fn a_failed_local_switch_refreshes_once_and_a_successful_one_does_not(cx: &mut TestAppContext) {
    let Some(h) = Harness::open(cx) else {
        return;
    };
    let root = std::env::temp_dir().join(format!("zeeterm-u79-s2b-{}", std::process::id()));
    let dir_a = root.join("a");
    let dir_b = root.join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let a = dir_a.display().to_string();
    let b = dir_b.display().to_string();
    for succeed in [false, true] {
        let target = dir_a
            .join(format!("got-{succeed}.bin"))
            .display()
            .to_string();
        h.with(cx, |view, window, cx| {
            view.auto_refresh_issued = [0; 2];
            view.local_auto = super::auto_refresh::AutoRefresh::default();
            view.local.path = a.clone();
            let seq = view.local_gate.next();
            view.local.loading = true;
            view.local.pending_path = Some(b.clone());
            let id = if succeed { 42 } else { 41 };
            view.transfers.push(row(id, Direction::Download, &target));
            view.apply(done(id, Direction::Download), window, cx);
            assert_eq!(view.auto_refresh_issued[1], 0, "切换期间不刷新");
            let result = if succeed {
                Ok(Vec::new())
            } else {
                Err(super::local_listing::ScanError::NotDir)
            };
            view.apply(
                super::SftpEvent::LocalListed {
                    reply: super::local_listing::LocalReply {
                        seq,
                        target: b.clone(),
                        result,
                    },
                    requested: b.clone(),
                    mode: super::model::NavMode::Visit,
                    notice: None,
                    initial: false,
                },
                window,
                cx,
            );
            if succeed {
                assert_eq!(view.local.path, b);
                assert_eq!(view.auto_refresh_issued[1], 0, "切换成功不再刷新");
                assert!(!view.local_auto.is_pending());
            } else {
                assert_eq!(view.local.path, a);
                assert!(view.local.pending_path.is_none());
                assert_eq!(view.auto_refresh_issued[1], 1, "切换失败补一次刷新");
            }
        });
    }
    let _ = std::fs::remove_dir_all(&root);
}
