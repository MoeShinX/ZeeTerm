//! 左右两栏各是一台服务器的端到端测试（U79 N1）：两个真实的 [`SftpDemo`] 各连一台进程内 SFTP 服务器
//! （`test_sftp_server`），走和界面一样的菜单 / 拖放入口，核对两边磁盘上的内容。不连任何真实服务器。

use std::sync::Arc;
use std::time::{Duration, Instant};

use ::gpui::{App, AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use zeeterm_core::sftp::transfer::{ConflictAction, TransferState};

use super::left_remote::relay_notice_text;
use super::menu::{MenuAction, Side};
use super::{Phase, SftpDemo};
use crate::ssh_backend::{SshSessionFactory, runtime};
use crate::test_sftp_server::{Options, TempRoot, spawn};
use crate::test_ssh_server::connect_trusting;

struct Server {
    root: TempRoot,
    known_hosts: TempRoot,
    addr: std::net::SocketAddr,
}

impl Server {
    fn start(tag: &str) -> Self {
        let root = TempRoot::new(tag);
        let known_hosts = TempRoot::new(&format!("{tag}-kh"));
        let addr = runtime()
            .expect("runtime")
            .block_on(spawn(root.path().into(), 0, Options { posix_rename: true }))
            .expect("起夹具服务器");
        Self {
            root,
            known_hosts,
            addr,
        }
    }

    fn dial(&self) -> Arc<SshSessionFactory> {
        SshSessionFactory::from_connection(
            runtime()
                .expect("runtime")
                .block_on(connect_trusting(self.addr, self.known_hosts.path())),
        )
    }
}

struct Dual<'a> {
    right: Entity<SftpDemo>,
    left: Entity<SftpDemo>,
    cx: &'a mut VisualTestContext,
}

impl<'a> Dual<'a> {
    /// 右栏连 `right`，左栏切到 `left`，等两边都连上。
    fn open(
        cx: &'a mut TestAppContext,
        left: Arc<SshSessionFactory>,
        right: Arc<SshSessionFactory>,
    ) -> Self {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::settings_store::AppSettings::init_for_test(cx);
        });
        let (right, cx) = cx.add_window_view(|window, cx| {
            let mut view = SftpDemo::new_embedded(window, cx, 900_101, Some(right), false);
            view.host_label = "db-1".to_owned();
            view
        });
        let left = cx.update(|window, cx| {
            let label = "web-1".to_owned();
            let child = cx.new(|cx| {
                SftpDemo::new_left_child(
                    window,
                    cx,
                    900_202,
                    label.clone(),
                    Some(left),
                    false,
                    false,
                )
            });
            right.update(cx, |view, cx| {
                view.attach_left_child(900_202, label, child.clone(), cx);
            });
            child
        });
        let mut dual = Self { right, left, cx };
        dual.wait("两边连上", |right, left| {
            right.phase == Phase::Ready && left.phase == Phase::Ready
        });
        dual
    }

    /// 反复取两边的后台事件，直到 `done`；超时就报出两边的状态。
    fn wait(&mut self, what: &str, done: impl Fn(&SftpDemo, &SftpDemo) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (right, left) = (self.right.clone(), self.left.clone());
            let finished = self.cx.update(|window, cx| {
                for view in [&right, &left] {
                    view.update(cx, |view, cx| view.poll_events(window, cx));
                }
                done(right.read(cx), left.read(cx))
            });
            self.cx.run_until_parked();
            if finished {
                return;
            }
            if Instant::now() > deadline {
                let report = self.read(|right, left| {
                    [right, left].map(|view| {
                        let rows: Vec<_> = view
                            .transfers
                            .iter()
                            .map(|row| (row.name.clone(), row.state.clone()))
                            .collect();
                        (view.status.clone(), rows)
                    })
                });
                panic!("等待超时（{what}）：{report:?}");
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn read<R>(&mut self, read: impl FnOnce(&SftpDemo, &SftpDemo) -> R) -> R {
        let (right, left) = (self.right.clone(), self.left.clone());
        self.cx
            .update(|_, cx: &mut App| read(right.read(cx), left.read(cx)))
    }

    /// 左栏里选 `name`，点右键菜单「传到右侧」。
    fn send_to_right(&mut self, name: &str) {
        let left = self.left.clone();
        self.cx.update(|window, cx| {
            left.update(cx, |view, cx| {
                let entry = view
                    .remote
                    .rows
                    .iter()
                    .find(|entry| entry.name == name)
                    .unwrap_or_else(|| panic!("左栏里没有 {name}"))
                    .clone();
                view.run_menu_action(
                    Side::Remote,
                    MenuAction::TransferToRight,
                    vec![entry],
                    false,
                    window,
                    cx,
                );
            });
        });
    }
}

/// 粘贴准备做完、队列里有任务而且都结束了。
fn settled(view: &SftpDemo) -> bool {
    view.busy.is_none()
        && !view.transfers.is_empty()
        && view.transfers.iter().all(|row| row.state.is_terminal())
}

#[::gpui::test]
fn folders_go_right_by_menu_and_files_come_back_by_drag(cx: &mut TestAppContext) {
    let (web, db) = (Server::start("dual-web"), Server::start("dual-db"));
    let body = vec![7u8; 300_000];
    web.root.write("tree/x/y/deep.bin", &body);
    web.root.mkdir("tree/empty/inner");
    web.root.mkdir("inbox");
    db.root.write("back.txt", b"from-db");
    let mut dual = Dual::open(cx, web.dial(), db.dial());

    dual.send_to_right("tree");
    dual.wait("左传右", |right, _| settled(right));
    assert_eq!(db.root.read("tree/x/y/deep.bin"), Some(body));
    assert!(db.root.exists("tree/empty/inner"), "空目录也要建出来");
    dual.wait("右栏自动刷新出新目录", |right, _| {
        right.remote.rows.iter().any(|entry| entry.name == "tree")
    });

    let (right, left) = (dual.right.clone(), dual.left.clone());
    dual.cx.update(|_, cx| {
        let drag = right.update(cx, |view, cx| {
            view.drag_payload(cx, Side::Remote, "/back.txt")
        });
        left.update(cx, |view, cx| {
            view.drop_pane_drag(Side::Remote, Some("/inbox".to_owned()), &drag, cx);
        });
    });
    dual.wait("右传左", |_, left| settled(left));
    assert_eq!(
        web.root.read("inbox/back.txt").as_deref(),
        Some(&b"from-db"[..])
    );
    let route = dual.read(|_, left| left.transfers[0].route_text());
    assert_eq!(route, "db-1:/back.txt → web-1:/inbox/back.txt");
}

#[::gpui::test]
fn the_same_path_on_both_servers_takes_the_source_content_and_deletes_stay_on_one_side(
    cx: &mut TestAppContext,
) {
    let (web, db) = (
        Server::start("dual-same-web"),
        Server::start("dual-same-db"),
    );
    web.root.write("same.txt", b"content-of-web");
    db.root.write("same.txt", b"db");
    let mut dual = Dual::open(cx, web.dial(), db.dial());

    dual.send_to_right("same.txt");
    dual.wait("同名询问", |right, _| !right.conflicts.is_empty());
    let right = dual.right.clone();
    dual.cx.update(|window, cx| {
        right.update(cx, |view, cx| {
            view.answer_conflict(ConflictAction::Overwrite, window, cx);
        });
    });
    dual.wait("覆盖完成", |right, _| settled(right));
    for root in [&web.root, &db.root] {
        assert_eq!(
            root.read("same.txt").as_deref(),
            Some(&b"content-of-web"[..])
        );
    }

    let left = dual.left.clone();
    dual.cx.update(|_, cx| {
        left.update(cx, |view, _| view.start_delete("/same.txt"))
            .expect("开始删除");
    });
    dual.wait("左栏删除完成", |_, left| left.deleting.is_none());
    assert!(!web.root.exists("same.txt"));
    assert!(db.root.exists("same.txt"), "删左栏的文件不能动右栏那台");
}

#[::gpui::test]
fn a_failed_copy_can_be_retried_after_the_source_reconnects(cx: &mut TestAppContext) {
    let (web, db) = (
        Server::start("dual-retry-web"),
        Server::start("dual-retry-db"),
    );
    web.root.write("f.txt", b"payload-of-web");
    let first = web.dial();
    let mut dual = Dual::open(cx, first.clone(), db.dial());

    // 源连接断了，左栏还没发现，这时发起的传输会失败。
    let connection = first.connection();
    runtime().expect("runtime").block_on(async {
        connection.disconnect().await.ok();
    });
    dual.send_to_right("f.txt");
    let right = dual.right.clone();
    dual.wait("任务失败、左栏转成断开", |right, left| {
        settled(right) && left.phase == Phase::Failed
    });
    let id = dual.read(|right, _| {
        let row = &right.transfers[0];
        assert!(
            matches!(row.state, TransferState::Failed(_)),
            "{:?}",
            row.state
        );
        row.id
    });

    // 源还没连上：拒绝并说明，行保持原样。
    dual.cx.update(|_, cx| {
        right.update(cx, |view, cx| view.retry_transfer(id, cx));
    });
    dual.read(|right, _| {
        assert!(right.status.contains("还没有连上"), "{}", right.status);
        assert!(matches!(right.transfers[0].state, TransferState::Failed(_)));
    });

    // 左栏用新连接连回同一台，再重试就能传完。
    let again = web.dial();
    let left = dual.left.clone();
    dual.cx.update(|_, cx| {
        left.update(cx, |view, cx| view.offer_factory(Some(again.clone()), cx));
    });
    dual.wait("左栏连回来", |_, left| left.phase == Phase::Ready);
    dual.cx.update(|_, cx| {
        right.update(cx, |view, cx| view.retry_transfer(id, cx));
    });
    dual.wait("重试结束", |right, _| settled(right));
    let state = dual.read(|right, _| right.transfers[0].state.clone());
    assert_eq!(state, TransferState::Done);
    assert_eq!(
        db.root.read("f.txt").as_deref(),
        Some(&b"payload-of-web"[..])
    );
}

#[::gpui::test]
fn the_relay_notice_is_still_there_once_the_left_pane_is_connected(cx: &mut TestAppContext) {
    let (web, db) = (
        Server::start("dual-note-web"),
        Server::start("dual-note-db"),
    );
    let mut dual = Dual::open(cx, web.dial(), db.dial());
    let status = dual.read(|right, _| right.status.clone());
    assert_eq!(status, relay_notice_text());

    // 只说一次：之后左栏的状态照常显示。
    let left = dual.left.clone();
    dual.cx.update(|_, cx| {
        left.update(cx, |view, cx| {
            view.navigate(Side::Remote, "/", super::model::NavMode::Refresh, cx);
            cx.notify();
        });
    });
    dual.wait("左栏刷新完", |right, left| {
        !left.remote.loading && right.status.starts_with("web-1 · ")
    });
}

/// 左右都是服务器时只有一栏是当前栏，跟着键盘走；键盘去了别处（队列、对话框）保持原样。
#[::gpui::test]
fn only_the_pane_with_the_keyboard_is_the_active_one(cx: &mut TestAppContext) {
    let (web, db) = (
        Server::start("dual-focus-web"),
        Server::start("dual-focus-db"),
    );
    let mut dual = Dual::open(cx, web.dial(), db.dial());
    let active = |dual: &mut Dual| {
        dual.cx.run_until_parked();
        dual.read(|right, left| {
            (
                left.is_active_pane(Side::Remote),
                right.is_active_pane(Side::Remote),
            )
        })
    };
    let (right, left) = (dual.right.clone(), dual.left.clone());
    dual.cx.update(|window, cx| {
        left.update(cx, |view, cx| view.focus_pane(Side::Remote, window, cx));
    });
    assert_eq!(active(&mut dual), (true, false));
    dual.cx.update(|window, cx| {
        right.update(cx, |view, cx| view.focus_pane(Side::Remote, window, cx));
    });
    assert_eq!(active(&mut dual), (false, true));
    dual.cx.update(|window, cx| {
        let filter = left.read(cx).remote.filter_input.clone();
        let handle = filter.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    assert_eq!(
        active(&mut dual),
        (true, false),
        "在左栏过滤框里打字也算左栏"
    );
    dual.cx.update(|window, cx| window.blur(cx));
    assert_eq!(active(&mut dual), (true, false), "键盘去了别处不改当前栏");

    // 换回本地：键盘交给本地栏，按原来的规则画。
    dual.cx.update(|window, cx| {
        right.update(cx, |view, cx| {
            view.request_left_target(super::left_remote::LeftTarget::Local, window, cx);
        });
    });
    let sides = dual.cx.update(|_, cx| {
        let view = right.read(cx);
        (
            view.is_active_pane(Side::Local),
            view.is_active_pane(Side::Remote),
        )
    });
    assert_eq!(sides, (true, false));
}

#[::gpui::test]
fn one_server_in_both_panes_refuses_copying_a_folder_into_itself(cx: &mut TestAppContext) {
    let web = Server::start("dual-self");
    web.root.write("dir/one.txt", b"1");
    web.root.write("dir/sub/two.txt", b"2");
    let factory = web.dial();
    let mut dual = Dual::open(cx, factory.clone(), factory);
    let status = dual.read(|right, _| right.status.clone());
    assert_ne!(status, relay_notice_text(), "同一台服务器不经本机中转");
    let (right, left) = (dual.right.clone(), dual.left.clone());
    dual.cx.update(|_, cx| {
        let drag = left.update(cx, |view, cx| view.drag_payload(cx, Side::Remote, "/dir"));
        right.update(cx, |view, cx| {
            view.drop_pane_drag(Side::Remote, Some("/dir/sub".to_owned()), &drag, cx);
        });
    });
    dual.wait("拒绝", |right, _| {
        right.busy.is_none() && right.status_is_error
    });
    assert!(!web.root.exists("dir/sub/dir"));
}
