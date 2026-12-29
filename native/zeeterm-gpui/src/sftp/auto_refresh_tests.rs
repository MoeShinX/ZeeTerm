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
    let temp = tempfile::Builder::new()
        .prefix("zeeterm-u79-s2-")
        .tempdir()
        .unwrap();
    let dir_a = temp.path().join("a");
    let dir_b = temp.path().join("b");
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
            view.remote_auto = super::auto_refresh::AutoRefresh::default();
            view.remote.path = "/srv/a".to_owned();
            let seq = view.listing.next();
            view.remote.loading = true;
            view.remote.pending_path = Some("/srv/b".to_owned());
            let id = if succeed { 32 } else { 31 };
            view.transfers
                .push(row(id, Direction::Upload, &format!("/srv/a/f{id}.bin")));
            view.apply(done(id, Direction::Upload), window, cx);
            assert_eq!(view.remote_auto.issued, 0, "切换期间不刷新");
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
                assert!(view.tick_auto_refresh(cx) || view.remote_auto.issued == 0);
                assert_eq!(
                    view.remote_auto.issued, 0,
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
                assert_eq!(view.remote_auto.issued, 1, "切换失败：补一次刷新");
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
        assert_eq!(view.remote_auto.issued, 1, "一秒内只刷一次");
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
        assert_eq!(view.remote_auto.issued, 2);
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
    let temp = tempfile::Builder::new()
        .prefix("zeeterm-u79-s2b-")
        .tempdir()
        .unwrap();
    let dir_a = temp.path().join("a");
    let dir_b = temp.path().join("b");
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
            view.local_auto = super::auto_refresh::AutoRefresh::default();
            view.local.path = a.clone();
            let seq = view.local_gate.next();
            view.local.loading = true;
            view.local.pending_path = Some(b.clone());
            let id = if succeed { 42 } else { 41 };
            view.transfers.push(row(id, Direction::Download, &target));
            view.apply(done(id, Direction::Download), window, cx);
            assert_eq!(view.local_auto.issued, 0, "切换期间不刷新");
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
                assert_eq!(view.local_auto.issued, 0, "切换成功不再刷新");
                assert!(!view.local_auto.is_pending());
            } else {
                assert_eq!(view.local.path, a);
                assert!(view.local.pending_path.is_none());
                assert_eq!(view.local_auto.issued, 1, "切换失败补一次刷新");
            }
        });
    }
}

/// U79 F3：本地栏用户同目录刷新在途时，自动刷新不能抢序号、不能把用户的提示文字顶掉。
#[gpui::test]
fn local_auto_refresh_must_not_steal_a_users_same_dir_refresh(cx: &mut TestAppContext) {
    let Some(h) = Harness::open(cx) else {
        return;
    };
    let temp = tempfile::Builder::new()
        .prefix("zeeterm-u79-f3-local-")
        .tempdir()
        .unwrap();
    let a = temp.path().display().to_string();
    // 先把建视图时的本地首屏和「主机不存在」的连接失败都收掉。
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(25));
        h.with(cx, |view, window, cx| {
            while let Ok(event) = view.events.try_recv() {
                view.apply(event, window, cx);
            }
        });
    }
    h.with(cx, |view, _window, cx| {
        view.local.path = a.clone();
        view.local.loading = false;
        view.local.pending_path = None;
        view.local_auto = super::auto_refresh::AutoRefresh::default();
        view.local_auto
            .mark(a.clone(), super::auto_refresh::same_local_dir);
        view.refresh_with_notice(super::menu::Side::Local, "DELETED-3".to_owned(), cx);
        // 读取在途：自动刷新必须按住，不能抢新序号。
        assert!(!view.tick_auto_refresh(cx), "同目录刷新在途时不该抢发");
    });
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(25));
        h.with(cx, |view, window, cx| {
            while let Ok(event) = view.events.try_recv() {
                view.apply(event, window, cx);
            }
        });
    }
    h.with(cx, |view, _, _| {
        assert!(
            view.status.contains("DELETED-3"),
            "status = {}",
            view.status
        );
    });
}

/// U79 F3：远端栏同目录刷新在途时不抢序号、提示留得住；慢目录读取（超过 1 秒）期间持续有上传完成，
/// 不会作废在途读取，回来后列表更新且立刻补下一轮；断线重连后自动刷新照常恢复。
#[gpui::test]
fn remote_same_dir_refresh_slow_listing_and_reconnect_keep_auto_refresh_working(
    cx: &mut TestAppContext,
) {
    let Some(h) = Harness::open(cx) else {
        return;
    };
    h.with(cx, |view, window, cx| {
        view.fixture = true;
        view.remote.path = "/srv/a".to_owned();
        view.remote.pending_path = None;
        view.remote_auto = super::auto_refresh::AutoRefresh::default();

        // 1. 远端同目录用户刷新在途：不能抢新序号，读回来后保留用户提示，再补一次安静刷新。
        let user_seq = view.listing.next();
        view.remote.loading = true;
        view.transfers
            .push(row(501, Direction::Upload, "/srv/a/up1.bin"));
        view.apply(done(501, Direction::Upload), window, cx);
        assert_eq!(view.remote_auto.issued, 0, "同目录刷新在途时不该抢发");
        assert!(view.listing.is_latest(user_seq), "不能抢走用户刷新的序号");
        view.apply(
            super::SftpEvent::Listed {
                seq: user_seq,
                path: "/srv/a".to_owned(),
                entries: Vec::new(),
                mode: super::model::NavMode::Refresh,
                notice: Some("DELETED-REMOTE".to_owned()),
            },
            window,
            cx,
        );
        assert!(
            view.status.contains("DELETED-REMOTE"),
            "自动刷新不能盖掉用户操作提示：{}",
            view.status
        );
        assert_eq!(view.remote_auto.issued, 1, "用户刷新回来后补一次安静刷新");

        // 2. 慢目录读取（已超过 1 秒）且期间持续有任务完成：在途期间不抢发，回来后立刻补下一轮。
        view.remote_auto.issued = 0;
        let slow_seq = view.listing.next();
        view.remote.loading = true;
        view.remote_auto.in_flight = true;
        view.remote_auto.last =
            Some(std::time::Instant::now() - super::auto_refresh::AUTO_REFRESH_INTERVAL * 2);
        view.transfers
            .push(row(502, Direction::Upload, "/srv/a/up2.bin"));
        view.apply(done(502, Direction::Upload), window, cx);
        assert!(
            view.listing.is_latest(slow_seq),
            "超过 1 秒的在途自动刷新不能被下一轮作废"
        );
        assert_eq!(view.remote_auto.issued, 0);
        // 慢读取终于回来：列表更新，紧接着把期间积压的标记补上。
        view.apply(
            super::SftpEvent::Listed {
                seq: slow_seq,
                path: "/srv/a".to_owned(),
                entries: Vec::new(),
                mode: super::model::NavMode::Auto,
                notice: None,
            },
            window,
            cx,
        );
        assert!(!view.remote_auto.in_flight);
        assert_eq!(view.remote_auto.issued, 1, "慢读取回来后立刻补发下一轮");

        // 3. 断线时正在读取/自动刷新：清掉在途标记，重连后新上传完成仍能自动刷新。
        view.remote_auto.issued = 0;
        view.remote_auto.last = None;
        view.remote.loading = true;
        view.remote_auto.in_flight = true;
        view.fixture = false;
        view.phase = super::Phase::Ready;
        view.mark_disconnected(cx);
        assert!(!view.remote.loading);
        assert!(!view.remote_auto.in_flight);
        // 模拟重连成功回来（断线时 engine_gen 已递增，新引擎用新代次）。
        view.fixture = true;
        view.phase = super::Phase::Ready;
        view.transfers
            .push(row(503, Direction::Upload, "/srv/a/up3.bin"));
        let epoch = view.engine_gen.load(std::sync::atomic::Ordering::SeqCst);
        let mut ev = done(503, Direction::Upload);
        if let super::SftpEvent::Transfer { generation, .. } = &mut ev {
            *generation = epoch;
        }
        view.apply(ev, window, cx);
        assert_eq!(view.remote_auto.issued, 1, "断线重连后自动刷新应正常恢复");
    });
}

/// U79 F3：从 A 切到 B 期间，A 和 B 各有上传完成：两个标记都不丢；
/// 切到 B 成功则补刷 B（不刷 A）；切到 B 失败留在 A 则补刷 A（B 的标记作废）。
#[gpui::test]
fn switching_to_b_tracks_both_source_and_destination_completions(cx: &mut TestAppContext) {
    let Some(h) = Harness::open(cx) else {
        return;
    };
    for succeed in [true, false] {
        h.with(cx, |view, window, cx| {
            view.fixture = true;
            view.remote_auto = super::auto_refresh::AutoRefresh::default();
            view.remote.path = "/srv/a".to_owned();
            let seq = view.listing.next();
            view.remote.loading = true;
            view.remote.pending_path = Some("/srv/b".to_owned());
            let base = if succeed { 600 } else { 610 };
            view.transfers
                .push(row(base, Direction::Upload, "/srv/a/in-a.bin"));
            view.apply(done(base, Direction::Upload), window, cx);
            view.transfers
                .push(row(base + 1, Direction::Upload, "/srv/b/in-b.bin"));
            view.apply(done(base + 1, Direction::Upload), window, cx);
            assert_eq!(view.remote_auto.issued, 0, "切换在途时不刷");
            assert_eq!(
                view.remote_auto.dirty.len(),
                2,
                "A 和 B 两个目录的待刷新标记都不能丢"
            );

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
                assert_eq!(
                    view.remote_auto.issued, 1,
                    "切到 B 成功：补刷一次 B，让切入期间落盘的文件看得见"
                );
                assert!(!view.remote_auto.is_pending(), "A 的旧标记应已作废");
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
                assert_eq!(view.remote_auto.issued, 1, "切到 B 失败留在 A：补刷一次 A");
                assert!(!view.remote_auto.is_pending(), "B 的标记应已作废");
            }
        });
    }
}
