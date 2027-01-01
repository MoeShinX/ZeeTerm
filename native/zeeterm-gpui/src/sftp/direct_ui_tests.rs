//! U80 P4 界面与统一传输队列单元测试：
//! - 入口可用性与置灰原因（「直传粘贴」`Ctrl+Shift+V` / `Cmd+Shift+V`、「直传到左侧 / 右侧」）；
//! - 探测失败与传输中途失败绝不自动退回本机中转；改用中转前先停远端进程并清理直传临时目录；
//! - 取消中 / 已取消 / 状态未知三种显示与操作限制（状态未知期间禁重试/改中转/移除/清除历史，「不再跟踪」需二次确认）；
//! - 与本机中转任务混排、U78 分组与表头计数、无暂停按钮、直传独立 2 并发名额、7 种顶层同名冲突面板选择。

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use ::gpui::{App, AppContext as _, Entity, TestAppContext, VisualTestContext};
use zeeterm_core::error::{Reason, reason_keys as rk};
use zeeterm_core::sftp::direct_copy::{
    DirectDirection, DirectEndpointSpec, DirectHost, DirectJobState, EntryKindTag,
    decode_land_script,
};
use zeeterm_core::sftp::path as remote_path;
use zeeterm_core::sftp::transfer::lock::TargetLocks;
use zeeterm_core::sftp::transfer::{Direction, TransferState};
use zeeterm_core::ssh::BoxFuture;
use zeeterm_core::ssh::connection::{ExecCapture, ExecStreamCapture, ExecStreamKind};

use super::dialogs::Dialog;
use super::direct_ui::{
    DirectClipMenuInfo, DirectRowMeta, DirectUiConflictAction, DirectUiMsg, direct_route_cache,
};
use super::menu::{
    ArchiveMenuState, ConnectionState, MenuAction, MenuContext, MenuFeatures, MenuNode,
    PeerTransferMenu, Side, build_direct_transfer_menu, build_menu, direct_paste_reason,
    direct_paste_shortcut,
};
use super::model::{Entry, EntryKind};
use super::queue::{QueueCounts, QueueGroup, RowFacts, group_rows, is_history_row, row_group};
use super::transfer::{clear_history_rows, remove_single_row};
use super::{Phase, SftpDemo, TransferRow};
use crate::error_text::reason_text;
use crate::ssh_backend::{SshSessionFactory, runtime};
use crate::test_sftp_server::{Options, TempRoot, spawn};
use crate::test_ssh_server::connect_trusting;

fn sample_entry(name: &str, kind: EntryKind) -> Entry {
    Entry {
        name: name.to_owned(),
        path: format!("/srv/{name}"),
        kind,
        target_kind: None,
        link_target: None,
        size: Some(128),
        mtime: None,
        permissions: Some(0o644),
        owner: Some("deploy".to_owned()),
        hidden: false,
        name_is_utf8: true,
    }
}

fn base_remote_menu_ctx(blank: bool, entries: Vec<Entry>) -> MenuContext {
    MenuContext {
        side: Side::Remote,
        blank,
        entries,
        current_dir: "/srv/data".to_owned(),
        clipboard: None,
        features: MenuFeatures {
            builtin_editor: true,
            clipboard: true,
            properties: true,
        },
        archive: Some(ArchiveMenuState::Pending),
        connection: ConnectionState::Connected,
        terminal_unavailable_reason: None,
        peer_transfer: None,
        hide_local_download: false,
        direct_clipboard: None,
        current_server_key: Some("deploy@db-1:22".to_owned()),
        this_view_id: 20,
    }
}

fn find_menu_item(nodes: &[MenuNode], action: MenuAction) -> Option<&MenuNode> {
    nodes.iter().find_map(|n| match n {
        MenuNode::Item { action: a, .. } if *a == action => Some(n),
        MenuNode::Submenu { children, .. } => find_menu_item(children, action),
        _ => None,
    })
}

#[test]
fn direct_paste_and_direct_peer_menu_availability_and_reasons() {
    // 1. 剪贴板为空 -> 置灰并写明「剪贴板是空的」
    let mut ctx = base_remote_menu_ctx(true, Vec::new());
    assert!(direct_paste_reason(&ctx).is_some());
    let blank_nodes = build_menu(&ctx);
    match find_menu_item(&blank_nodes, MenuAction::DirectPaste) {
        Some(MenuNode::Item {
            shortcut, reason, ..
        }) => {
            assert_eq!(*shortcut, Some(direct_paste_shortcut()));
            assert!(reason.as_deref().unwrap_or("").contains("剪贴板"));
        }
        other => panic!("缺少直传粘贴项：{other:?}"),
    }

    // 2. 剪贴板来自本地 -> 置灰并说明是本地文件
    ctx.clipboard = Some((Side::Local, 1));
    ctx.direct_clipboard = Some(DirectClipMenuInfo {
        side: Side::Local,
        count: 1,
        server_key: None,
        view_id: 10,
        source_connected: true,
    });
    let r_local = direct_paste_reason(&ctx).expect("本地剪贴板不可直传");
    assert!(
        r_local.contains("本地") || r_local.contains("local"),
        "{r_local}"
    );

    // 3. 剪贴板来自同一台服务器 -> 置灰并说明同一台服务器请用普通粘贴
    ctx.clipboard = Some((Side::Remote, 1));
    ctx.direct_clipboard = Some(DirectClipMenuInfo {
        side: Side::Remote,
        count: 1,
        server_key: Some("deploy@db-1:22".to_owned()),
        view_id: 21,
        source_connected: true,
    });
    let r_same = direct_paste_reason(&ctx).expect("同一台服务器不可直传");
    assert!(
        r_same.contains("同一台") || r_same.contains("same server"),
        "{r_same}"
    );

    // 4. 剪贴板来自另一台服务器但源已断开 -> 置灰并说明源未连接
    ctx.direct_clipboard = Some(DirectClipMenuInfo {
        side: Side::Remote,
        count: 2,
        server_key: Some("deploy@web-1:22".to_owned()),
        view_id: 11,
        source_connected: false,
    });
    let r_src_down = direct_paste_reason(&ctx).expect("源断开不可直传");
    assert!(
        r_src_down.contains("未连接") || r_src_down.contains("not connected"),
        "{r_src_down}"
    );

    // 5. 剪贴板来自另一台已连接服务器、目标也已连接且有当前目录 -> 可用！
    ctx.direct_clipboard.as_mut().unwrap().source_connected = true;
    assert_eq!(direct_paste_reason(&ctx), None);

    // 目标断开或无当前目录 -> 置灰
    let mut down_ctx = ctx.clone();
    down_ctx.connection = ConnectionState::Down;
    assert!(direct_paste_reason(&down_ctx).is_some());
    let mut empty_dir_ctx = ctx.clone();
    empty_dir_ctx.current_dir.clear();
    assert!(direct_paste_reason(&empty_dir_ctx).is_some());

    // 本地栏右键菜单不出现「直传粘贴」
    let mut local_ctx = ctx.clone();
    local_ctx.side = Side::Local;
    assert!(find_menu_item(&build_menu(&local_ctx), MenuAction::DirectPaste).is_none());

    // 6. 双服务器模式：「直传到右侧 / 左侧」紧跟在「传到右侧 / 左侧」下方；同机或未连接时置灰
    let mut dual_ctx =
        base_remote_menu_ctx(false, vec![sample_entry("app.tar.gz", EntryKind::File)]);
    dual_ctx.peer_transfer = Some(PeerTransferMenu {
        to_right: true,
        target_host: "db-1".to_owned(),
        target_dir: "/srv/data".to_owned(),
        target_ready: true,
        source_ready: true,
        same_server: false,
    });
    let dual_nodes = build_menu(&dual_ctx);
    let pos_relay = dual_nodes
        .iter()
        .position(|n| {
            matches!(
                n,
                MenuNode::Item {
                    action: MenuAction::TransferToRight,
                    ..
                }
            )
        })
        .expect("传到右侧");
    let pos_direct = dual_nodes
        .iter()
        .position(|n| {
            matches!(
                n,
                MenuNode::Item {
                    action: MenuAction::DirectTransferToRight,
                    reason: None,
                    ..
                }
            )
        })
        .expect("直传到右侧启用");
    assert_eq!(pos_direct, pos_relay + 1, "直传到右侧紧跟在传到右侧下方");

    dual_ctx.peer_transfer.as_mut().unwrap().same_server = true;
    let same_srv_nodes = build_menu(&dual_ctx);
    match find_menu_item(&same_srv_nodes, MenuAction::DirectTransferToRight) {
        Some(MenuNode::Item {
            reason: Some(why), ..
        }) => assert!(
            why.contains("同一台") || why.contains("same server"),
            "{why}"
        ),
        other => panic!("同机双栏应置灰直传：{other:?}"),
    }
}

fn make_direct_test_row(id: u64, dstate: DirectJobState, waiting_conflict: bool) -> TransferRow {
    let mut row = TransferRow::new(
        id,
        format!("item-{id}"),
        Direction::RemoteCopy,
        None,
        format!("/src/item-{id}"),
        format!("/dst/item-{id}"),
    );
    row.source_host = Some("web-1".to_owned());
    row.target_host = Some("db-1".to_owned());
    row.total_files = 1;
    row.total_bytes = 1024;
    row.done_bytes = if dstate == DirectJobState::Done {
        1024
    } else {
        256
    };
    row.speed_bps = if dstate == DirectJobState::Transferring {
        10_000
    } else {
        0
    };
    row.state = match &dstate {
        DirectJobState::Queued => TransferState::Queued,
        DirectJobState::Probing | DirectJobState::Preparing => TransferState::Planning,
        DirectJobState::Transferring | DirectJobState::Verifying | DirectJobState::Cancelling => {
            TransferState::Running
        }
        DirectJobState::StatusUnknown => TransferState::WaitingReconnect,
        DirectJobState::NeedsAttention(_) if waiting_conflict => TransferState::WaitingConflict,
        DirectJobState::NeedsAttention(r) => TransferState::Failed(reason_text(r)),
        DirectJobState::Done => TransferState::Done,
        DirectJobState::Cancelled => TransferState::Cancelled,
        DirectJobState::Skipped => TransferState::Skipped,
    };
    let unconfirmed = matches!(
        &dstate,
        DirectJobState::NeedsAttention(r) if r.key() == rk::DIRECT_PROCESS_STOP_UNCONFIRMED
    );
    row.direct = Some(DirectRowMeta {
        state: dstate,
        waiting_conflict,
        is_resuming: false,
        switching_to_relay: false,
        removing: false,
        process_stop_unconfirmed: unconfirmed,
        temp_dir_prepared: false,
        direction_used: Some(DirectDirection::Push),
        address_used: Some("deploy@10.20.1.12:22".to_owned()),
        percent: None,
        verified_summary: Some("已核对数量和大小：1 个文件，共 1.0 KB".to_owned()),
        scan_progress: None,
        temp_dir: format!("/dst/.zeeterm-direct-tmp-zt_t_{id}"),
        remote_started: true,
    });
    row
}

#[test]
fn mixed_queue_grouping_counts_menus_and_clear_history_follow_u80_table() {
    let mut relay_running = TransferRow::new(
        1,
        "relay-run.bin".to_owned(),
        Direction::RemoteCopy,
        None,
        "/a/relay-run.bin".to_owned(),
        "/b/relay-run.bin".to_owned(),
    );
    relay_running.state = TransferState::Running;
    relay_running.speed_bps = 5_000;

    let mut relay_done = TransferRow::new(
        2,
        "relay-done.bin".to_owned(),
        Direction::Download,
        None,
        "/a/relay-done.bin".to_owned(),
        "C:\\tmp\\relay-done.bin".to_owned(),
    );
    relay_done.state = TransferState::Done;
    relay_done.total_files = 1;
    relay_done.done_files = 1;
    relay_done.total_bytes = 512;
    relay_done.done_bytes = 512;

    let rows = vec![
        relay_running,
        relay_done,
        make_direct_test_row(101, DirectJobState::Probing, false),
        make_direct_test_row(102, DirectJobState::Preparing, false),
        make_direct_test_row(103, DirectJobState::Transferring, false),
        make_direct_test_row(104, DirectJobState::Verifying, false),
        make_direct_test_row(105, DirectJobState::Cancelling, false),
        make_direct_test_row(106, DirectJobState::Queued, false),
        make_direct_test_row(107, DirectJobState::StatusUnknown, false),
        make_direct_test_row(
            108,
            DirectJobState::NeedsAttention(Reason::new(
                rk::DIRECT_RECONNECT_TARGET_CHANGED,
                "同名冲突",
            )),
            true,
        ),
        make_direct_test_row(
            109,
            DirectJobState::NeedsAttention(Reason::new(rk::DIRECT_VERIFY_MISMATCH, "核对不一致")),
            false,
        ),
        make_direct_test_row(
            110,
            DirectJobState::NeedsAttention(Reason::new(
                rk::DIRECT_RSYNC_PARTIAL_FAILURE,
                "部分失败",
            )),
            false,
        ),
        make_direct_test_row(111, DirectJobState::Done, false),
        make_direct_test_row(112, DirectJobState::Cancelled, false),
        make_direct_test_row(113, DirectJobState::Skipped, false),
    ];

    let facts: Vec<RowFacts<'_>> = rows.iter().map(|r| r.facts()).collect();

    assert_eq!(row_group(&facts[2]), QueueGroup::Active);
    assert_eq!(row_group(&facts[3]), QueueGroup::Active);
    assert_eq!(row_group(&facts[4]), QueueGroup::Active);
    assert_eq!(row_group(&facts[5]), QueueGroup::Active);
    assert_eq!(row_group(&facts[6]), QueueGroup::Active);
    assert_eq!(row_group(&facts[7]), QueueGroup::Queued);
    assert_eq!(row_group(&facts[8]), QueueGroup::PausedOrReconnect);
    assert_eq!(row_group(&facts[9]), QueueGroup::Attention);
    assert_eq!(row_group(&facts[10]), QueueGroup::Attention);
    assert_eq!(row_group(&facts[11]), QueueGroup::Attention);
    assert_eq!(row_group(&facts[12]), QueueGroup::History);
    assert_eq!(row_group(&facts[13]), QueueGroup::History);
    assert_eq!(row_group(&facts[14]), QueueGroup::History);

    let counts = QueueCounts::from_rows(&facts);
    assert_eq!(counts.active, 6);
    assert_eq!(counts.running_speed_bps, 15_000);
    assert_eq!(counts.waiting, 2);
    assert_eq!(counts.needs_answer, 1);
    assert_eq!(counts.failed, 2);
    assert_eq!(counts.done, 2);
    assert_eq!(counts.cancelled, 1);
    assert_eq!(counts.skipped, 1);
    assert_eq!(group_rows(&facts, true).history_count, 4);

    for r in rows.iter().filter(|r| r.is_direct()) {
        let menu = build_direct_transfer_menu(r.direct.as_ref().unwrap());
        assert!(
            !menu.iter().any(|n| matches!(
                n,
                MenuNode::Item {
                    action: MenuAction::TransferPause | MenuAction::TransferResume,
                    ..
                }
            )),
            "直传行绝不能出现暂停/继续按钮：{menu:?}"
        );
    }
    let unknown_menu = build_direct_transfer_menu(rows[8].direct.as_ref().unwrap());
    assert_eq!(unknown_menu.len(), 1);
    assert!(matches!(
        unknown_menu[0],
        MenuNode::Item {
            action: MenuAction::TransferAbandonTracking,
            ..
        }
    ));
    let failed_menu = build_direct_transfer_menu(rows[11].direct.as_ref().unwrap());
    let failed_actions: Vec<MenuAction> = failed_menu
        .iter()
        .filter_map(|n| match n {
            MenuNode::Item { action, .. } => Some(*action),
            _ => None,
        })
        .collect();
    assert_eq!(
        failed_actions,
        vec![
            MenuAction::TransferRetry,
            MenuAction::TransferSwitchToRelay,
            MenuAction::TransferRemove,
        ]
    );

    let mut mutable_rows = rows;
    let mut expanded = HashSet::from([107u64, 110, 111]);
    let cleared = clear_history_rows(&mut mutable_rows, &mut expanded, None);
    assert_eq!(cleared, 4);
    assert!(
        mutable_rows
            .iter()
            .any(|r| r.id == 107 && !is_history_row(&r.facts())),
        "StatusUnknown 绝不能被清除历史清掉"
    );
    assert!(
        mutable_rows.iter().any(|r| r.id == 110),
        "失败行绝不能被清除历史清掉"
    );
    assert!(
        !remove_single_row(&mut mutable_rows, &mut expanded, None, 107),
        "StatusUnknown 不能按普通终态移除"
    );
}

// ---------------------------------------------------------------------------
// 进程内假 DirectHost（配合真实 SftpDemo + 进程内 test_sftp_server 驱动完整 GPUI 端到端测试）
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MemNode {
    kind: EntryKindTag,
    bytes: Vec<u8>,
    mtime: i64,
    ctime: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiFakeMode {
    Normal,
    AuthDenied,
    HangTransfer,
    FailMidTransfer,
    /// 连接没断，但开不了跑 rsync 的通道。
    ChannelFails,
}

static NEXT_FAKE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct UiFakeDirectHost {
    key: String,
    boot_id: String,
    home_dir: String,
    internal_ip: String,
    closed: AtomicBool,
    refuse_stop_task: AtomicBool,
    hold_verify_scan: AtomicBool,
    arm_peer_verify_hold_after_rsync: AtomicBool,
    mode: Mutex<UiFakeMode>,
    fs: Mutex<BTreeMap<String, MemNode>>,
    write_clock: std::sync::atomic::AtomicI64,
    procs: Mutex<Vec<(u32, String)>>,
    next_pid: Mutex<u32>,
    peer: Mutex<Option<Weak<UiFakeDirectHost>>>,
    mirror_local_root: Option<std::path::PathBuf>,
    rsync_runs: std::sync::atomic::AtomicUsize,
    /// 每条新连接一个代次，和真实连接一样。
    epoch: u64,
}

impl UiFakeDirectHost {
    fn new(
        key: &str,
        boot_id: &str,
        internal_ip: &str,
        mirror_root: Option<std::path::PathBuf>,
    ) -> Arc<Self> {
        let mut fs = BTreeMap::new();
        for dir in ["/", "/home", "/home/deploy"] {
            fs.insert(
                dir.to_owned(),
                MemNode {
                    kind: EntryKindTag::Dir,
                    bytes: Vec::new(),
                    mtime: 10,
                    ctime: 10,
                },
            );
        }
        Arc::new(Self {
            key: key.to_owned(),
            boot_id: boot_id.to_owned(),
            home_dir: "/home/deploy".to_owned(),
            internal_ip: internal_ip.to_owned(),
            closed: AtomicBool::new(false),
            refuse_stop_task: AtomicBool::new(false),
            hold_verify_scan: AtomicBool::new(false),
            arm_peer_verify_hold_after_rsync: AtomicBool::new(false),
            mode: Mutex::new(UiFakeMode::Normal),
            fs: Mutex::new(fs),
            write_clock: std::sync::atomic::AtomicI64::new(100),
            procs: Mutex::new(Vec::new()),
            next_pid: Mutex::new(4000),
            peer: Mutex::new(None),
            mirror_local_root: mirror_root,
            rsync_runs: std::sync::atomic::AtomicUsize::new(0),
            epoch: NEXT_FAKE_EPOCH.fetch_add(1, Ordering::SeqCst),
        })
    }

    fn link(a: &Arc<Self>, b: &Arc<Self>) {
        *a.peer.lock().unwrap() = Some(Arc::downgrade(b));
        *b.peer.lock().unwrap() = Some(Arc::downgrade(a));
    }

    fn put_file(&self, path: &str, bytes: &[u8]) {
        let norm = remote_path::normalize(path);
        let mut fs = self.fs.lock().unwrap();
        let mut cur = String::new();
        let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
        for seg in &parts[..parts.len().saturating_sub(1)] {
            cur.push('/');
            cur.push_str(seg);
            fs.entry(cur.clone()).or_insert_with(|| MemNode {
                kind: EntryKindTag::Dir,
                bytes: Vec::new(),
                mtime: 10,
                ctime: 10,
            });
        }
        let tick = self.write_clock.fetch_add(1, Ordering::SeqCst);
        fs.insert(
            norm.clone(),
            MemNode {
                kind: EntryKindTag::File,
                bytes: bytes.to_vec(),
                mtime: tick,
                ctime: tick,
            },
        );
        drop(fs);
        if let Some(root) = &self.mirror_local_root
            && !norm.starts_with("/home/deploy/.zeeterm-direct-")
        {
            let rel = norm.trim_start_matches('/');
            let local_p = root.join(rel);
            if let Some(parent) = local_p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(local_p, bytes);
        }
    }

    fn put_dir(&self, path: &str) {
        let norm = remote_path::normalize(path);
        self.fs.lock().unwrap().insert(
            norm.clone(),
            MemNode {
                kind: EntryKindTag::Dir,
                bytes: Vec::new(),
                mtime: 100,
                ctime: 100,
            },
        );
        if let Some(root) = &self.mirror_local_root {
            let rel = norm.trim_start_matches('/');
            let _ = std::fs::create_dir_all(root.join(rel));
        }
    }

    fn read_file(&self, path: &str) -> Option<Vec<u8>> {
        self.fs
            .lock()
            .unwrap()
            .get(&remote_path::normalize(path))
            .filter(|n| n.kind == EntryKindTag::File)
            .map(|n| n.bytes.clone())
    }

    fn has_temp_dirs_under(&self, dir: &str) -> bool {
        let norm = remote_path::normalize(dir);
        let prefix = if norm == "/" {
            "/.zeeterm-direct-tmp-".to_owned()
        } else {
            format!("{norm}/.zeeterm-direct-tmp-")
        };
        self.fs
            .lock()
            .unwrap()
            .keys()
            .any(|k| k.starts_with(&prefix))
    }

    fn live_proc_count(&self) -> usize {
        self.procs.lock().unwrap().len()
    }
}

fn unquote_var(script: &str, prefix: &str) -> Option<String> {
    let idx = script.find(prefix)?;
    let rest = &script[idx + prefix.len()..];
    let rest = rest.strip_prefix('\'')?;
    let mut out = String::new();
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if rest[i..].starts_with("'\\''") {
                out.push('\'');
                i += 4;
                continue;
            }
            return Some(out);
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    None
}

fn unquote_all(mut s: &str) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(start) = s.find('\'') {
        let bytes = &s.as_bytes()[start + 1..];
        let mut val = Vec::new();
        let mut i = 0;
        let mut closed = false;
        while i < bytes.len() {
            if bytes[i] == b'\'' {
                if bytes[i..].starts_with(b"'\\''") {
                    val.push(b'\'');
                    i += 4;
                    continue;
                }
                s = &s[start + 1 + i + 1..];
                closed = true;
                break;
            }
            val.push(bytes[i]);
            i += 1;
        }
        out.push(String::from_utf8_lossy(&val).into_owned());
        if !closed {
            break;
        }
    }
    out
}

fn ok_exec(stdout: impl Into<String>) -> ExecCapture {
    ExecCapture {
        stdout: stdout.into(),
        stderr: String::new(),
        stdout_truncated_bytes: 0,
        stderr_truncated_bytes: 0,
        exit_code: Some(0),
        timed_out: false,
        cancelled: false,
        duration_ms: 1,
    }
}

impl DirectHost for UiFakeDirectHost {
    fn server_key(&self) -> &str {
        &self.key
    }

    fn connection_epoch(&self) -> u64 {
        self.epoch
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn exec_script<'a>(
        &'a self,
        script: &'a str,
        _wait: Duration,
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<ExecCapture, zeeterm_core::error::ZeetermError>> {
        Box::pin(async move {
            if self.is_closed() {
                return Err(zeeterm_core::error::ZeetermError::Shell(Reason::new(
                    rk::CONNECTION_CLOSED,
                    "closed",
                )));
            }
            if cancel.load(Ordering::SeqCst) {
                return Ok(ExecCapture {
                    cancelled: true,
                    exit_code: None,
                    ..ok_exec("")
                });
            }
            if script.starts_with("# zt-op: host-prereq\n") {
                return Ok(ok_exec(format!(
                    "OS=Linux\nHAS_SSH=1\nHAS_RSYNC=1\nRSYNC_LINE=rsync  version 3.5.0  protocol version 32\nBOOT_ID={}\nHAS_LN_T=1\nSSH_CONN=10.20.1.1 51000 {} 22\n",
                    self.boot_id, self.internal_ip
                )));
            }
            if script.starts_with("# zt-op: write-token\n") {
                let pos = script.find(".zeeterm-direct-id-").unwrap();
                let name: String = script[pos..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                    .collect();
                let val = unquote_var(script, "printf '%s\\n' ").unwrap();
                self.put_file(&remote_path::join(&self.home_dir, &name), val.as_bytes());
                return Ok(ok_exec(format!("BOOT_ID={}\n", self.boot_id)));
            }
            if script.starts_with("# zt-op: write-ssh-cfg\n") {
                let pos = script.find(".zeeterm-direct-ssh-").unwrap();
                let name: String = script[pos..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                    .collect();
                let body = unquote_var(script, "printf '%s' ").unwrap();
                self.put_file(&remote_path::join(&self.home_dir, &name), body.as_bytes());
                return Ok(ok_exec(""));
            }
            if script.starts_with("# zt-op: remove-home-temp\n") {
                if let Some(pos) = script.find(".zeeterm-direct-") {
                    let name: String = script[pos..]
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                        .collect();
                    let full = remote_path::join(&self.home_dir, &name);
                    self.fs.lock().unwrap().remove(&full);
                }
                return Ok(ok_exec(""));
            }
            if script.starts_with("# zt-op: ssh-g\n") {
                return Ok(ok_exec("proxycommand none\n"));
            }
            if script.starts_with("# zt-op: ssh-probe\n") {
                if *self.mode.lock().unwrap() == UiFakeMode::AuthDenied {
                    return Ok(ExecCapture {
                        stdout: String::new(),
                        stderr: "deploy@peer: Permission denied (publickey,password).\n".to_owned(),
                        exit_code: Some(255),
                        ..ok_exec("")
                    });
                }
                let pos = script.find(".zeeterm-direct-id-").unwrap();
                let token_name: String = script[pos..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                    .collect();
                let peer = self
                    .peer
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .expect("peer");
                let tok = peer
                    .read_file(&remote_path::join(&peer.home_dir, &token_name))
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                return Ok(ok_exec(format!(
                    "REMOTE_TOKEN={tok}\nREMOTE_BOOT_ID={}\nREMOTE_RSYNC=1\n",
                    peer.boot_id
                )));
            }
            if script.starts_with("# zt-op: query-home\n") {
                return Ok(ok_exec(format!("HOME={}\n", self.home_dir)));
            }
            if script.starts_with("# zt-op: realpath-boot-batch\n") {
                let mut out = format!("BOOT={}\n", self.boot_id);
                let lines: Vec<&str> = script.lines().collect();
                for (i, line) in lines.iter().enumerate() {
                    if let Some(p_raw) = unquote_var(line, "p=") {
                        let p = remote_path::normalize(&p_raw);
                        if let Some(item_line) = lines
                            .get(i + 2)
                            .and_then(|l| l.strip_prefix("printf 'ITEM="))
                        {
                            let idx_s = item_line.split("\\t").next().unwrap_or("0");
                            out.push_str(&format!("ITEM={idx_s}\t{p}\n"));
                        }
                    }
                }
                return Ok(ok_exec(out));
            }
            if script.starts_with("# zt-op: cleanup-runner-files\n") {
                return Ok(ok_exec(""));
            }
            if script.starts_with("# zt-op: check-symlink-dirs\n") {
                return Ok(ok_exec("OK=1\n"));
            }
            if script.starts_with("# zt-op: prepare-temp-dir\n") {
                let root = unquote_var(script, "root=").unwrap();
                let tmp = unquote_var(script, "tmp=").unwrap();
                self.put_dir(&root);
                self.put_dir(&tmp);
                return Ok(ok_exec("READY=1\n"));
            }
            if script.starts_with("# zt-op: prepare-stage-dir\n") {
                let st = remote_path::normalize(&unquote_var(script, "d=").unwrap());
                let inside = format!("{st}/");
                self.fs
                    .lock()
                    .unwrap()
                    .retain(|k, _| !k.starts_with(&inside));
                self.put_dir(&st);
                return Ok(ok_exec(""));
            }
            if script.starts_with("# zt-op: exclusive-mkdir-batch\n") {
                let mut out = String::new();
                for line in script.lines() {
                    let Some(rest) = line.strip_prefix("do_one ") else {
                        continue;
                    };
                    let idx_s = rest.split_whitespace().next().unwrap();
                    let quoted = unquote_all(rest);
                    let d = remote_path::normalize(&quoted[0]);
                    let owned = quoted[1] == "1";
                    let exists = self.fs.lock().unwrap().contains_key(&d);
                    if exists {
                        if owned {
                            out.push_str(&format!("ITEM={idx_s}|OK\n"));
                            continue;
                        } else {
                            out.push_str(&format!("ITEM={idx_s}|TAKEN\n"));
                            break;
                        }
                    }
                    self.put_dir(&d);
                    out.push_str(&format!("ITEM={idx_s}|CREATED\n"));
                }
                return Ok(ok_exec(out));
            }
            if script.starts_with("# zt-op: chmod-top-dirs-batch\n") {
                return Ok(ok_exec("CHMOD_OK=1\n"));
            }
            if script.starts_with("# zt-op: sub-mkdir-batch\n") {
                let mut out = String::from("UMASK=0022\n");
                for line in script.lines().filter(|l| l.starts_with("sub_dir '")) {
                    let q = unquote_all(line);
                    self.put_dir(&q[2]);
                    out.push_str(&format!("ITEM={}|CREATED|\n", q[0]));
                }
                return Ok(ok_exec(out));
            }
            if script.starts_with("# zt-op: land-staged-batch\n") {
                let mut out = String::new();
                for item in decode_land_script(script) {
                    let st = remote_path::normalize(&item.staged_path);
                    let dst = remote_path::normalize(&item.final_path);
                    let mut fs = self.fs.lock().unwrap();
                    let current = fs.get(&dst).map(|n| (n.bytes.len() as u64, n.mtime));
                    if current != item.expected.map(|e| (e.size, e.mtime_sec)) {
                        out.push_str(&format!("ITEM={}|BLOCKED|\n", item.index));
                        continue;
                    }
                    let Some(node) = fs.remove(&st) else {
                        out.push_str(&format!("ITEM={}|GONE|\n", item.index));
                        continue;
                    };
                    let (size, tick, bytes) = (node.bytes.len(), node.mtime, node.bytes.clone());
                    fs.insert(dst.clone(), node);
                    drop(fs);
                    if let Some(root) = &self.mirror_local_root {
                        let local_p = root.join(dst.trim_start_matches('/'));
                        if let Some(p) = local_p.parent() {
                            let _ = std::fs::create_dir_all(p);
                        }
                        let _ = std::fs::write(local_p, bytes);
                    }
                    // 每次写入的时间都不同，拿它当 inode
                    out.push_str(&format!(
                        "ITEM={}|HERE|1|{tick}|{size}|{tick}|{tick}\n",
                        item.index
                    ));
                }
                return Ok(ok_exec(out));
            }
            if script.starts_with("# zt-op: remove-temp-dir\n") {
                let d = remote_path::normalize(&unquote_var(script, "d=").unwrap());
                let prefix = format!("{d}/");
                self.fs
                    .lock()
                    .unwrap()
                    .retain(|k, _| k != &d && !k.starts_with(&prefix));
                if let Some(root) = &self.mirror_local_root {
                    let _ = std::fs::remove_dir_all(root.join(d.trim_start_matches('/')));
                }
                return Ok(ok_exec("CLEANED=1\n"));
            }
            if script.starts_with("# zt-op: stop-task\n") {
                if self.refuse_stop_task.load(Ordering::SeqCst) {
                    return Ok(ok_exec("STOP_RESULT=UNCONFIRMED\n"));
                }
                let tag = unquote_var(script, "tag=").unwrap();
                self.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                return Ok(ok_exec("STOP_RESULT=STOPPED\n"));
            }
            if script.starts_with("# zt-op: clean-stale-temp\n") {
                return Ok(ok_exec("STATUS=GONE\n"));
            }
            Ok(ok_exec(""))
        })
    }

    fn exec_script_streaming<'a>(
        &'a self,
        script: &'a str,
        _idle_timeout: Option<Duration>,
        _tail_bytes: usize,
        cancel: &'a AtomicBool,
        on_chunk: &'a (dyn Fn(ExecStreamKind, &[u8]) + Send + Sync),
    ) -> BoxFuture<'a, Result<ExecStreamCapture, zeeterm_core::error::ZeetermError>> {
        Box::pin(async move {
            if self.is_closed() {
                return Err(zeeterm_core::error::ZeetermError::Shell(Reason::new(
                    rk::CONNECTION_CLOSED,
                    "closed",
                )));
            }
            if script.starts_with("# zt-op: scan-tree\n") {
                while self.hold_verify_scan.load(Ordering::SeqCst)
                    && !cancel.load(Ordering::SeqCst)
                    && !self.is_closed()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let root = remote_path::normalize(&unquote_var(script, "root=").unwrap());
                let tops_line = script
                    .lines()
                    .find(|l| l.starts_with("for item in "))
                    .unwrap();
                let raw_tops = &tops_line["for item in ".len()..tops_line.len() - "; do".len()];
                let wanted: std::collections::HashSet<String> = unquote_all(raw_tops)
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect();
                let root_prefix = if root == "/" {
                    "/".to_owned()
                } else {
                    format!("{root}/")
                };
                let snap: Vec<(String, MemNode)> = self
                    .fs
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let mut out = Vec::new();
                for (p, n) in snap {
                    let Some(rel) = p.strip_prefix(&root_prefix) else {
                        continue;
                    };
                    let top_seg = rel.split('/').next().unwrap_or(rel);
                    if rel.is_empty() || !wanted.contains(top_seg) {
                        continue;
                    }
                    let (code, mode_oct) = match n.kind {
                        EntryKindTag::File => ("F", "644"),
                        EntryKindTag::Dir => ("D", "755"),
                        EntryKindTag::Symlink => ("L", "0"),
                        EntryKindTag::Special => ("S", "0"),
                    };
                    out.extend_from_slice(
                        format!(
                            "{code}\0./{rel}\0{}\0{}\0{}\0{mode_oct}\0",
                            n.bytes.len(),
                            n.mtime,
                            n.ctime
                        )
                        .as_bytes(),
                    );
                }
                if !out.is_empty() {
                    on_chunk(ExecStreamKind::Stdout, &out);
                }
                return Ok(ExecStreamCapture {
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    stdout_total_bytes: out.len() as u64,
                    stderr_total_bytes: 0,
                    exit_code: Some(0),
                    timed_out: false,
                    cancelled: false,
                    duration_ms: 1,
                });
            }

            if script.starts_with("# zt-op: land-receipts\n") {
                return Ok(ExecStreamCapture {
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    stdout_total_bytes: 0,
                    stderr_total_bytes: 0,
                    exit_code: Some(0),
                    timed_out: false,
                    cancelled: false,
                    duration_ms: 1,
                });
            }
            if script.starts_with("# zt-op: stage-idents\n") {
                let stage = format!("{}/", unquote_var(script, "d=").unwrap());
                let mut out = String::new();
                for (path, n) in self.fs.lock().unwrap().iter() {
                    if let Some(rel) = path.strip_prefix(&stage)
                        && n.kind == EntryKindTag::File
                    {
                        let (size, tick) = (n.bytes.len(), n.mtime);
                        out.push_str(&format!("1\0{tick}\0{size}\0{tick}\0{rel}\0"));
                    }
                }
                on_chunk(ExecStreamKind::Stdout, out.as_bytes());
                return Ok(ExecStreamCapture {
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    stdout_total_bytes: out.len() as u64,
                    stderr_total_bytes: 0,
                    exit_code: Some(0),
                    timed_out: false,
                    cancelled: false,
                    duration_ms: 1,
                });
            }

            let tag = unquote_var(script, "ZT_TASK=").unwrap();
            self.rsync_runs.fetch_add(1, Ordering::SeqCst);
            let peer = self
                .peer
                .lock()
                .unwrap()
                .as_ref()
                .and_then(Weak::upgrade)
                .expect("peer");
            let pid = {
                let mut g = self.next_pid.lock().unwrap();
                *g += 1;
                *g
            };
            self.procs.lock().unwrap().push((pid, tag.clone()));
            peer.procs.lock().unwrap().push((pid + 1000, tag.clone()));
            on_chunk(
                ExecStreamKind::Stdout,
                format!("__ZT_PID={pid}\n").as_bytes(),
            );

            let mode = *self.mode.lock().unwrap();
            if mode == UiFakeMode::ChannelFails {
                self.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                peer.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                return Err(zeeterm_core::error::ZeetermError::Shell(Reason::new(
                    rk::DIRECT_EXEC_FAILED,
                    "channel open failed",
                )));
            }
            if mode == UiFakeMode::HangTransfer {
                on_chunk(
                    ExecStreamKind::Stdout,
                    b"      1,024  50%    1.00MB/s    0:00:01 (xfr#1, to-chk=1/2)\r",
                );
                while !cancel.load(Ordering::SeqCst) && !self.is_closed() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                if self.is_closed() {
                    return Err(zeeterm_core::error::ZeetermError::Shell(Reason::new(
                        rk::CONNECTION_CLOSED,
                        "closed",
                    )));
                }
                return Ok(ExecStreamCapture {
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    stdout_total_bytes: 32,
                    stderr_total_bytes: 0,
                    exit_code: None,
                    timed_out: false,
                    cancelled: true,
                    duration_ms: 10,
                });
            }
            if mode == UiFakeMode::FailMidTransfer {
                return Ok(ExecStreamCapture {
                    stdout_tail: String::new(),
                    stderr_tail:
                        "rsync: write failed on \"/data.bin\": No space left on device (28)\n"
                            .to_owned(),
                    stdout_total_bytes: 0,
                    stderr_total_bytes: 64,
                    exit_code: Some(11),
                    timed_out: false,
                    cancelled: false,
                    duration_ms: 5,
                });
            }

            let raw = zeeterm_core::sftp::direct_copy::decode_files_from_write_script(script)
                .expect("decode printf '%b' files-from list");
            let rels: Vec<String> = raw
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8(s.to_vec()).unwrap())
                .collect();
            let rsync_line = script
                .lines()
                .find(|l| l.starts_with("rsync "))
                .unwrap()
                .trim_end_matches(" &");
            let after_sep = rsync_line.split(" -- ").nth(1).unwrap();
            let src_root = unquote_var(after_sep, "").unwrap();
            let second_start = after_sep.find("' ").unwrap() + 2;
            let dst_spec = unquote_var(&after_sep[second_start..], "").unwrap();
            let dst_root = dst_spec.rsplit_once(':').unwrap().1.to_owned();

            for rel in &rels {
                let sp = remote_path::join(&src_root, rel);
                let dp = remote_path::join(&dst_root, rel);
                let node = self
                    .fs
                    .lock()
                    .unwrap()
                    .get(&remote_path::normalize(&sp))
                    .cloned();
                if let Some(n) = node {
                    match n.kind {
                        EntryKindTag::Dir => peer.put_dir(&dp),
                        EntryKindTag::File => {
                            peer.put_file(&dp, &n.bytes);
                        }
                        _ => {}
                    }
                }
            }
            self.procs.lock().unwrap().retain(|(_, t)| t != &tag);
            peer.procs.lock().unwrap().retain(|(_, t)| t != &tag);
            if self
                .arm_peer_verify_hold_after_rsync
                .swap(false, Ordering::SeqCst)
            {
                peer.hold_verify_scan.store(true, Ordering::SeqCst);
            }
            Ok(ExecStreamCapture {
                stdout_tail: String::new(),
                stderr_tail: String::new(),
                stdout_total_bytes: 32,
                stderr_total_bytes: 0,
                exit_code: Some(0),
                timed_out: false,
                cancelled: false,
                duration_ms: 2,
            })
        })
    }
}

struct InProcServer {
    root: TempRoot,
    kh: TempRoot,
    addr: std::net::SocketAddr,
}

impl InProcServer {
    fn start(tag: &str) -> Self {
        let root = TempRoot::new(tag);
        let kh = TempRoot::new(&format!("{tag}-kh"));
        let addr = runtime()
            .expect("rt")
            .block_on(spawn(root.path().into(), 0, Options { posix_rename: true }))
            .expect("spawn sftp");
        Self { root, kh, addr }
    }

    fn factory(&self) -> Arc<SshSessionFactory> {
        SshSessionFactory::from_connection(
            runtime()
                .expect("rt")
                .block_on(connect_trusting(self.addr, self.kh.path())),
        )
    }
}

/// 直传名额是全进程共用的：用到它的测试一个一个跑，互不抢名额。
static DIRECT_SERIAL: Mutex<()> = Mutex::new(());

struct DirectDualHarness<'a> {
    _serial: std::sync::MutexGuard<'static, ()>,
    right: Entity<SftpDemo>,
    left: Entity<SftpDemo>,
    host_left: Arc<UiFakeDirectHost>,
    host_right: Arc<UiFakeDirectHost>,
    cx: &'a mut VisualTestContext,
}

impl<'a> DirectDualHarness<'a> {
    fn open(cx: &'a mut TestAppContext, s_left: &InProcServer, s_right: &InProcServer) -> Self {
        let serial = DIRECT_SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::settings_store::AppSettings::init_for_test(cx);
        });
        let f_left = s_left.factory();
        let f_right = s_right.factory();
        let key_left = f_left
            .connection()
            .identity()
            .unwrap_or("deploy@web-1:22")
            .to_owned();
        let key_right = f_right
            .connection()
            .identity()
            .unwrap_or("deploy@db-1:22")
            .to_owned();
        direct_route_cache().invalidate_host(&key_left);
        direct_route_cache().invalidate_host(&key_right);

        let host_left = UiFakeDirectHost::new(
            &key_left,
            "boot-web-1",
            "10.20.1.11",
            Some(s_left.root.path().to_path_buf()),
        );
        let host_right = UiFakeDirectHost::new(
            &key_right,
            "boot-db-1",
            "10.20.1.12",
            Some(s_right.root.path().to_path_buf()),
        );
        UiFakeDirectHost::link(&host_left, &host_right);

        let (right, cx) = cx.add_window_view(|window, cx| {
            let mut v = SftpDemo::new_embedded(window, cx, 910_101, Some(f_right), false);
            v.host_label = "db-1".to_owned();
            v
        });
        let left = cx.update(|window, cx| {
            let label = "web-1".to_owned();
            let child = cx.new(|cx| {
                SftpDemo::new_left_child(
                    window,
                    cx,
                    910_202,
                    label.clone(),
                    Some(f_left),
                    false,
                    false,
                )
            });
            right.update(cx, |v, cx| {
                v.attach_left_child(910_202, label, child.clone(), cx)
            });
            child
        });

        let mut h = Self {
            _serial: serial,
            right,
            left,
            host_left,
            host_right,
            cx,
        };
        h.wait("两边就绪", |r, l| {
            r.phase == Phase::Ready && l.phase == Phase::Ready
        });

        let (hl, hr) = (Arc::clone(&h.host_left), Arc::clone(&h.host_right));
        let (left_e, right_e) = (h.left.clone(), h.right.clone());
        h.cx.update(|_, cx| {
            left_e.update(cx, |v, _| {
                v.set_test_direct_endpoint(
                    hl,
                    DirectEndpointSpec {
                        label: "web-1".to_owned(),
                        saved_host: "10.20.1.11".to_owned(),
                        saved_port: 22,
                        username: "deploy".to_owned(),
                    },
                );
            });
            right_e.update(cx, |v, _| {
                v.set_test_direct_endpoint(
                    hr,
                    DirectEndpointSpec {
                        label: "db-1".to_owned(),
                        saved_host: "10.20.1.12".to_owned(),
                        saved_port: 22,
                        username: "deploy".to_owned(),
                    },
                );
            });
        });
        h
    }

    fn wait(&mut self, what: &str, pred: impl Fn(&SftpDemo, &SftpDemo) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (r, l) = (self.right.clone(), self.left.clone());
            let ok = self.cx.update(|window, cx| {
                r.update(cx, |v, cx| v.poll_events(window, cx));
                l.update(cx, |v, cx| v.poll_events(window, cx));
                pred(r.read(cx), l.read(cx))
            });
            self.cx.run_until_parked();
            if ok {
                return;
            }
            assert!(Instant::now() <= deadline, "等待超时：{what}");
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    fn read<R>(&mut self, f: impl FnOnce(&SftpDemo, &SftpDemo) -> R) -> R {
        let (r, l) = (self.right.clone(), self.left.clone());
        self.cx.update(|_, cx: &mut App| f(r.read(cx), l.read(cx)))
    }

    fn click_direct_to_right(&mut self, name: &str) {
        let left = self.left.clone();
        self.cx.update(|window, cx| {
            left.update(cx, |v, cx| {
                let entry = v
                    .remote
                    .rows
                    .iter()
                    .find(|e| e.name == name)
                    .unwrap_or_else(|| panic!("左栏没有 {name}"))
                    .clone();
                v.run_menu_action(
                    Side::Remote,
                    MenuAction::DirectTransferToRight,
                    vec![entry],
                    false,
                    window,
                    cx,
                );
            });
        });
    }
}

#[::gpui::test]
fn probe_unavailable_opens_dialog_and_never_auto_falls_back_to_relay(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-unavail-l"),
        InProcServer::start("u80-unavail-r"),
    );
    s_left.root.write("secret.bin", b"direct-or-explicit-relay");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    *h.host_left.mode.lock().unwrap() = UiFakeMode::AuthDenied;
    *h.host_right.mode.lock().unwrap() = UiFakeMode::AuthDenied;
    h.host_left
        .put_file("/secret.bin", b"direct-or-explicit-relay");

    // 1. 点「直传到右侧」-> 检测失败 -> 弹「无法直传」对话框（含推/拉两个方向的原因），绝不自动跑中转！
    h.click_direct_to_right("secret.bin");
    h.wait("弹出无法直传对话框", |r, _| {
        matches!(r.dialog, Some(Dialog::DirectUnavailable(_)))
    });
    h.read(|r, _| {
        let Some(Dialog::DirectUnavailable(d)) = &r.dialog else {
            panic!("应打开 DirectUnavailable 对话框");
        };
        assert!(!d.push_lines.is_empty(), "推方向原因不能为空");
        assert!(!d.pull_lines.is_empty(), "拉方向原因不能为空");
        assert!(
            r.transfers.iter().all(|row| row.is_direct()),
            "用户没点之前绝不能自动创建任何本机中转任务"
        );
    });
    assert!(
        !s_right.root.exists("secret.bin"),
        "探测失败且用户未点中转时目标上绝不能有任何文件"
    );

    // 2. 用户点「取消」关闭弹窗 -> 仍然 0 个传输任务，文件不传
    let right = h.right.clone();
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| v.close_dialog(window, cx));
    });
    h.read(|r, _| {
        assert!(r.dialog.is_none());
        assert!(r.transfers.is_empty());
    });
    assert!(!s_right.root.exists("secret.bin"));

    // 3. 再次尝试直传 -> 弹窗后用户主动点「改用本机中转」-> 这才排进本机中转并完成传输！
    h.click_direct_to_right("secret.bin");
    h.wait("再次弹出无法直传对话框", |r, _| {
        matches!(r.dialog, Some(Dialog::DirectUnavailable(_)))
    });
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| v.confirm_direct_unavailable_relay(window, cx));
    });
    h.wait("本机中转完成", |r, _| {
        r.busy.is_none()
            && r.transfers.len() == 1
            && !r.transfers[0].is_direct()
            && r.transfers[0].state == TransferState::Done
    });
    assert_eq!(
        s_right.root.read("secret.bin").as_deref(),
        Some(&b"direct-or-explicit-relay"[..])
    );
}

#[::gpui::test]
fn cancelling_cancelled_status_unknown_and_abandon_tracking_flow(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-states-l"),
        InProcServer::start("u80-states-r"),
    );
    s_left.root.write("hang1.bin", b"part1");
    s_left.root.write("hang2.bin", b"part2");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    *h.host_left.mode.lock().unwrap() = UiFakeMode::HangTransfer;
    h.host_left.put_file("/hang1.bin", b"part1");
    h.host_left.put_file("/hang2.bin", b"part2");

    // 1. 正常连接下点取消：进「取消中」-> 停掉两端进程后进「已取消」
    h.click_direct_to_right("hang1.bin");
    h.wait("进入传输中", |r, _| {
        r.transfers
            .first()
            .and_then(|row| row.direct.as_ref())
            .is_some_and(|m| m.state == DirectJobState::Transferring)
    });
    let first_id = h.read(|r, _| r.transfers[0].id);
    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.cancel_transfer(first_id, cx));
    });
    h.read(|r, _| {
        let m = r.transfers[0].direct.as_ref().unwrap();
        assert_eq!(m.state, DirectJobState::Cancelling);
    });
    h.wait("两端确认退出后进已取消", |r, _| {
        r.transfers[0]
            .direct
            .as_ref()
            .is_some_and(|m| m.state == DirectJobState::Cancelled)
    });
    assert_eq!(h.host_left.live_proc_count(), 0);
    assert_eq!(h.host_right.live_proc_count(), 0);

    // 2. 传输中断线 -> 进「状态未知，等待重连」，期间禁重试/改中转/移除/清除历史，「不再跟踪」需二次确认才放锁移除！
    let target_key = h.host_right.server_key().to_owned();
    h.click_direct_to_right("hang2.bin");
    h.wait("第二个任务进入传输中", |r, _| {
        r.transfers
            .get(1)
            .and_then(|row| row.direct.as_ref())
            .is_some_and(|m| m.state == DirectJobState::Transferring)
    });
    let second_id = h.read(|r, _| r.transfers[1].id);
    assert!(
        TargetLocks::remote()
            .try_acquire_remote(&target_key, "/hang2.bin")
            .is_err(),
        "直传进行中必须占住 TargetLocks::remote()"
    );

    h.host_right.closed.store(true, Ordering::SeqCst);
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.handle_direct_disconnect(cx));
    });
    h.read(|r, _| {
        let m = r.transfers[1].direct.as_ref().unwrap();
        assert_eq!(m.state, DirectJobState::StatusUnknown);
    });

    // 状态未知期间：重试、改中转、移除、清除历史全部不能动这条记录，锁依然牢牢占着！
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| {
            v.retry_transfer(second_id, cx);
            v.switch_direct_to_relay(second_id, cx);
            v.remove_transfer(second_id, cx);
            v.clear_finished(cx);
        });
    });
    h.read(|r, _| {
        assert_eq!(r.transfers.len(), 1);
        assert_eq!(r.transfers[0].id, second_id);
        assert_eq!(
            r.transfers[0].direct.as_ref().unwrap().state,
            DirectJobState::StatusUnknown
        );
    });
    assert!(
        TargetLocks::remote()
            .try_acquire_remote(&target_key, "/hang2.bin")
            .is_err(),
        "状态未知期间绝不能提前释放 TargetLocks"
    );

    // 点「不再跟踪」-> 先弹二次确认框（还未释放锁、未移除）
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| {
            v.ask_abandon_direct_tracking(second_id, window, cx)
        });
    });
    h.read(|r, _| {
        assert!(matches!(r.dialog, Some(Dialog::DirectAbandon(_))));
        assert_eq!(r.transfers.len(), 1);
    });
    assert!(
        TargetLocks::remote()
            .try_acquire_remote(&target_key, "/hang2.bin")
            .is_err()
    );

    // 在确认框里确认「不再跟踪」-> 移除记录并释放锁！
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| v.confirm_abandon_direct_tracking(window, cx));
    });
    h.read(|r, _| {
        assert!(r.dialog.is_none());
        assert!(r.transfers.is_empty());
    });
    assert!(
        TargetLocks::remote()
            .try_acquire_remote(&target_key, "/hang2.bin")
            .is_ok(),
        "用户确认不再跟踪后释放本机目标锁"
    );
}

#[::gpui::test]
fn mid_transfer_failure_never_auto_relays_and_switch_cleans_remote_first_plus_conflict_and_concurrency(
    cx: &mut TestAppContext,
) {
    let (s_left, s_right) = (
        InProcServer::start("u80-midfail-l"),
        InProcServer::start("u80-midfail-r"),
    );
    s_left.root.write("data.bin", b"fresh-data");
    s_left.root.write("dup/new.txt", b"new-in-dup");
    s_left.root.write("dup/same.txt", b"from-source");
    s_right.root.write("dup/same.txt", b"keep-on-target");
    s_left.root.write("q1.bin", b"1");
    s_left.root.write("q2.bin", b"2");
    s_left.root.write("q3.bin", b"3");

    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    h.host_left.put_file("/data.bin", b"fresh-data");
    h.host_left.put_file("/dup/new.txt", b"new-in-dup");
    h.host_left.put_file("/dup/same.txt", b"from-source");
    h.host_right.put_file("/dup/same.txt", b"keep-on-target");
    h.host_left.put_file("/q1.bin", b"1");
    h.host_left.put_file("/q2.bin", b"2");
    h.host_left.put_file("/q3.bin", b"3");

    // 1. 传输中途失败：停在 NeedsAttention，绝不自动转中转；点「改用本机中转」先停远端进程、清临时目录，再走中转传完！
    *h.host_left.mode.lock().unwrap() = UiFakeMode::FailMidTransfer;
    h.click_direct_to_right("data.bin");
    h.wait("中途失败停在需要处理", |r, _| {
        r.transfers
            .first()
            .and_then(|row| row.direct.as_ref())
            .is_some_and(|m| matches!(m.state, DirectJobState::NeedsAttention(_)))
    });
    assert!(
        !s_right.root.exists("data.bin"),
        "中途失败绝不能自动改走中转"
    );
    assert!(
        h.host_right.has_temp_dirs_under("/"),
        "失败后临时目录先保留给重试用"
    );
    assert_eq!(
        h.host_left.live_proc_count(),
        0,
        "传输报错进入需要处理前已主动停掉执行机进程"
    );
    assert_eq!(
        h.host_right.live_proc_count(),
        0,
        "传输报错进入需要处理前已主动停掉对端进程"
    );

    // 模拟两端仍有带该 ZT_TASK 的残余子进程，验证点「改用本机中转」在启动中转前也会先按 ZT_TASK 查停两端并清掉临时目录！
    let (fail_id, fail_tag) = h.read(|r, _| {
        let id = r.transfers[0].id;
        let tag = r.direct_jobs[&id].task_tag.clone();
        (id, tag)
    });
    h.host_left
        .procs
        .lock()
        .unwrap()
        .push((8881, fail_tag.clone()));
    h.host_right.procs.lock().unwrap().push((8882, fail_tag));
    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.switch_direct_to_relay(fail_id, cx));
    });
    h.wait(
        "停掉远端并清完临时目录后由本机中转完成",
        |r, _| {
            r.busy.is_none()
                && r.transfers.len() == 1
                && !r.transfers[0].is_direct()
                && r.transfers[0].state == TransferState::Done
        },
    );
    assert_eq!(
        h.host_left.live_proc_count(),
        0,
        "改用中转前必须停掉执行机进程"
    );
    assert_eq!(
        h.host_right.live_proc_count(),
        0,
        "改用中转前必须停掉对端进程"
    );
    assert!(
        !h.host_right.has_temp_dirs_under("/"),
        "改用中转前必须清掉直传临时目录"
    );
    assert_eq!(
        s_right.root.read("data.bin").as_deref(),
        Some(&b"fresh-data"[..])
    );

    // 2. 清掉刚才的中转历史，接着验证顶层目录同名冲突面板（选「合并，同名文件跳过」）
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.clear_finished(cx));
    });
    *h.host_left.mode.lock().unwrap() = UiFakeMode::Normal;
    h.click_direct_to_right("dup");
    h.wait("出现顶层目录同名询问面板", |r, _| {
        r.front_direct_conflict().is_some()
    });
    h.read(|r, _| {
        let (_, c, _) = r.front_direct_conflict().unwrap();
        assert!(c.is_dir);
        assert_eq!(c.top_name, "dup");
    });
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| {
            v.answer_direct_conflict(DirectUiConflictAction::DirMergeSkipExisting, window, cx);
        });
    });
    h.wait("目录合并跳过同名完成后进入历史", |r, _| {
        r.transfers
            .first()
            .and_then(|row| row.direct.as_ref())
            .is_some_and(|m| m.state == DirectJobState::Done)
    });
    assert_eq!(
        h.host_right.read_file("/dup/new.txt").as_deref(),
        Some(&b"new-in-dup"[..])
    );
    assert_eq!(
        h.host_right.read_file("/dup/same.txt").as_deref(),
        Some(&b"keep-on-target"[..]),
        "同名文件按选择保留原文件"
    );

    // 3. 验证直传独立并发上限 = 2：同时发起 3 个直传任务，前 2 个进入进行中，第 3 个停在「排队」（Queued）！
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.clear_finished(cx));
    });
    *h.host_left.mode.lock().unwrap() = UiFakeMode::HangTransfer;
    h.click_direct_to_right("q1.bin");
    h.click_direct_to_right("q2.bin");
    h.click_direct_to_right("q3.bin");
    h.wait("前两个跑起来、第三个排在队里", |r, _| {
        if r.transfers.len() != 3 {
            return false;
        }
        let running = r
            .transfers
            .iter()
            .filter(|row| {
                row.direct
                    .as_ref()
                    .is_some_and(|m| m.state == DirectJobState::Transferring)
            })
            .count();
        let queued = r
            .transfers
            .iter()
            .filter(|row| {
                row.direct
                    .as_ref()
                    .is_some_and(|m| m.state == DirectJobState::Queued)
            })
            .count();
        running == 2 && queued == 1
    });

    // 把 3 个挂起的直传任务全部取消收尾
    let ids: Vec<u64> = h.read(|r, _| r.transfers.iter().map(|row| row.id).collect());
    for id in ids {
        h.cx.update(|_, cx| {
            right.update(cx, |v, cx| v.cancel_transfer(id, cx));
        });
    }
    h.wait("三个任务全部取消完毕", |r, _| {
        r.transfers.iter().all(|row| {
            row.direct
                .as_ref()
                .is_some_and(|m| m.state == DirectJobState::Cancelled)
        })
    });
}

/// H6.1 & H6.3（界面）：移除失败任务时若停不掉远端进程，行和本机目标锁都必须留在原处，
/// 且转入 `process_stop_unconfirmed`（禁移除、禁改中转、清除历史不清，提供「重新检查」和带确认框的「不再跟踪」）。
#[::gpui::test]
fn h6_ui_remove_keeps_row_and_locks_when_process_stop_fails(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-h6rm-l"),
        InProcServer::start("u80-h6rm-r"),
    );
    s_left.root.write("stuck.bin", b"payload");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    h.host_left.put_file("/stuck.bin", b"payload");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::FailMidTransfer;
    h.click_direct_to_right("stuck.bin");
    h.wait("先进入普通失败态", |r, _| {
        r.transfers
            .first()
            .and_then(|row| row.direct.as_ref())
            .is_some_and(|m| {
                matches!(m.state, DirectJobState::NeedsAttention(_)) && !m.is_process_unconfirmed()
            })
    });

    // 重新给该会话挂上目标锁并令目标主机拒绝确认停进程，模拟移除时远端进程停不掉！
    let (job_id, target_key) = h.read(|r, _| {
        let id = r.transfers[0].id;
        let key = r.current_direct_endpoint().unwrap().server_key;
        r.direct_jobs[&id]
            .session
            .try_lock()
            .unwrap()
            .acquire_target_locks()
            .unwrap();
        (id, key)
    });
    h.host_right.refuse_stop_task.store(true, Ordering::SeqCst);

    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| {
            let _ = v.remove_direct_transfer(job_id, cx);
        });
    });

    h.wait("移除被拦下并转入进程状态未确认", |r, _| {
        r.transfers
            .first()
            .and_then(|row| row.direct.as_ref())
            .is_some_and(|m| m.is_process_unconfirmed() && !m.removing)
    });

    // 行还在、锁也还在；不能移除、不能改中转、清除历史也不清；菜单提供「重新检查」与「不再跟踪」
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.clear_finished(cx));
    });
    h.read(|r, _| {
        assert_eq!(r.transfers.len(), 1, "停不掉进程时绝不能先把行删掉");
        let meta = r.transfers[0].direct.as_ref().unwrap();
        assert!(meta.is_process_unconfirmed());
        assert!(!meta.can_remove_row());
        assert!(!meta.can_switch_to_relay_row());
        assert!(meta.can_abandon_row());
        let menu = build_direct_transfer_menu(meta);
        assert!(find_menu_item(&menu, MenuAction::TransferRemove).is_none());
        assert!(find_menu_item(&menu, MenuAction::TransferSwitchToRelay).is_none());
        assert!(find_menu_item(&menu, MenuAction::TransferAbandonTracking).is_some());
        assert!(find_menu_item(&menu, MenuAction::TransferRetry).is_some());
    });
    assert!(
        TargetLocks::remote()
            .try_acquire_remote(&target_key, "/stuck.bin")
            .is_err(),
        "停不掉进程时本机目标锁必须继续占住"
    );

    // 远端进程恢复可停后，点「重新检查」（retry_direct_transfer）先停旧进程再传完并释放锁
    h.host_right.refuse_stop_task.store(false, Ordering::SeqCst);
    *h.host_left.mode.lock().unwrap() = UiFakeMode::Normal;
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.retry_direct_transfer(job_id, cx));
    });
    h.wait("重新检查停掉旧进程后传输完成", |r, _| {
        r.transfers
            .first()
            .and_then(|row| row.direct.as_ref())
            .is_some_and(|m| m.state == DirectJobState::Done)
    });
    assert!(
        TargetLocks::remote()
            .try_acquire_remote(&target_key, "/stuck.bin")
            .is_ok()
    );
}

// ---- U80 审核复现 ----

fn review_state(r: &SftpDemo) -> Option<DirectJobState> {
    r.transfers
        .first()
        .and_then(|row| row.direct.as_ref())
        .map(|m| m.state.clone())
}

fn review_reconnect_right(h: &mut DirectDualHarness<'_>) {
    h.host_right.closed.store(false, Ordering::SeqCst);
    let (right, host) = (h.right.clone(), Arc::clone(&h.host_right));
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| {
            v.set_test_direct_endpoint(
                host,
                DirectEndpointSpec {
                    label: "db-1".to_owned(),
                    saved_host: "10.20.1.12".to_owned(),
                    saved_port: 22,
                    username: "deploy".to_owned(),
                },
            );
            v.resume_unknown_direct_jobs_if_connected(cx);
        });
    });
}

/// H1（界面）：传输中断线再连上，没点过取消，应当传完。
#[::gpui::test]
fn review_h1_ui_reconnect_without_cancel_finishes(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-rv1-l"),
        InProcServer::start("u80-rv1-r"),
    );
    s_left.root.write("rv1.bin", b"part1");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    *h.host_left.mode.lock().unwrap() = UiFakeMode::HangTransfer;
    h.host_left.put_file("/rv1.bin", b"part1");
    h.click_direct_to_right("rv1.bin");
    h.wait("传输中", |r, _| {
        review_state(r) == Some(DirectJobState::Transferring)
    });
    h.host_right.closed.store(true, Ordering::SeqCst);
    let right = h.right.clone();
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.handle_direct_disconnect(cx)));
    h.wait("状态未知", |r, _| {
        review_state(r) == Some(DirectJobState::StatusUnknown)
    });
    *h.host_left.mode.lock().unwrap() = UiFakeMode::Normal;
    std::thread::sleep(Duration::from_millis(200));
    review_reconnect_right(&mut h);
    h.wait("重连后有结果", |r, _| {
        matches!(
            review_state(r),
            Some(
                DirectJobState::Done
                    | DirectJobState::Cancelled
                    | DirectJobState::NeedsAttention(_)
            )
        )
    });
    assert_eq!(h.read(|r, _| review_state(r)), Some(DirectJobState::Done));
}

/// H8 / H9（界面）：连接已经断了、界面还没收到断线通知时点取消，重连后绝不能继续传。
#[::gpui::test]
fn review_h8_ui_cancel_on_closed_connection_is_remembered(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-rv8-l"),
        InProcServer::start("u80-rv8-r"),
    );
    s_left.root.write("rv8.bin", b"part1");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    *h.host_left.mode.lock().unwrap() = UiFakeMode::HangTransfer;
    h.host_left.put_file("/rv8.bin", b"part1");
    h.click_direct_to_right("rv8.bin");
    h.wait("传输中", |r, _| {
        review_state(r) == Some(DirectJobState::Transferring)
    });
    h.host_right.closed.store(true, Ordering::SeqCst);
    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| {
            let id = v.transfers[0].id;
            v.cancel_transfer(id, cx);
        })
    });
    h.wait("状态未知", |r, _| {
        review_state(r) == Some(DirectJobState::StatusUnknown)
    });
    let remembered = h.read(|r, _| {
        let id = r.transfers[0].id;
        r.direct_jobs[&id]
            .session
            .try_lock()
            .unwrap()
            .cancel_requested()
    });
    assert!(remembered, "用户点过取消，标记却没记下来");

    // H9 补充：接着重连，结果必须是「已取消」，且不能启动任何新的 rsync！
    *h.host_left.mode.lock().unwrap() = UiFakeMode::Normal;
    let runs_before = h.host_left.rsync_runs.load(Ordering::SeqCst);
    review_reconnect_right(&mut h);
    h.wait("重连后确认停止并转为已取消", |r, _| {
        review_state(r) == Some(DirectJobState::Cancelled)
    });
    assert_eq!(
        h.host_left.rsync_runs.load(Ordering::SeqCst),
        runs_before,
        "记住取消后重连绝不能再跑新的 rsync"
    );
}

/// H1（界面）：检测阶段断线，重连后不能卡在「排队中」，也不能变成「已取消」。
#[::gpui::test]
fn review_h1b_ui_disconnect_while_probing_recovers(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-rv9-l"),
        InProcServer::start("u80-rv9-r"),
    );
    s_left.root.write("rv9.bin", b"part1");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    h.host_left.put_file("/rv9.bin", b"part1");
    h.click_direct_to_right("rv9.bin");
    // 点下去的同一时刻断线：此时任务还在检测
    assert_eq!(
        h.read(|r, _| review_state(r)),
        Some(DirectJobState::Probing)
    );
    h.host_right.closed.store(true, Ordering::SeqCst);
    let right = h.right.clone();
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.handle_direct_disconnect(cx)));
    std::thread::sleep(Duration::from_millis(300));
    review_reconnect_right(&mut h);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && h.read(|r, _| review_state(r)) != Some(DirectJobState::Done)
    {
        h.wait("推进事件", |_, _| true);
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(h.read(|r, _| review_state(r)), Some(DirectJobState::Done));
}

/// H4（界面）：合并已有目录时，中断期间目标目录里冒出别人放的文件，重连后在「需要处理」列出变化文件并让用户重新选择，选「合并，同名覆盖」后传完。
#[::gpui::test]
fn h4_ui_rechoosing_on_nested_dir_change_completes(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-h4ui-l"),
        InProcServer::start("u80-h4ui-r"),
    );
    s_left.root.write("cfg/app.toml", b"new-app");
    s_right.root.write("cfg/existing.toml", b"keep-me");

    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    h.host_left.put_dir("/cfg");
    h.host_left.put_file("/cfg/app.toml", b"new-app");
    h.host_right.put_dir("/cfg");
    h.host_right.put_file("/cfg/existing.toml", b"keep-me");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::HangTransfer;

    h.click_direct_to_right("cfg");
    h.wait("初次同名目录面板", |r, _| {
        r.front_direct_conflict().is_some()
    });
    let right = h.right.clone();
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| {
            v.answer_direct_conflict(DirectUiConflictAction::DirMergeSkipExisting, window, cx);
        });
    });
    h.wait("进入传输中", |r, _| {
        review_state(r) == Some(DirectJobState::Transferring)
    });

    // 断线期间目标目录里被外部放进了同名 cfg/app.toml
    h.host_right.put_file("/cfg/app.toml", b"foreign-app");
    h.host_right.closed.store(true, Ordering::SeqCst);
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.handle_direct_disconnect(cx)));
    h.wait("进入状态未知", |r, _| {
        review_state(r) == Some(DirectJobState::StatusUnknown)
    });

    *h.host_left.mode.lock().unwrap() = UiFakeMode::Normal;
    review_reconnect_right(&mut h);
    h.wait(
        "重连后弹出包含变化文件清单的目录重选面板",
        |r, _| {
            r.front_direct_conflict()
                .is_some_and(|(_, c, _)| c.changed_files == vec!["cfg/app.toml".to_owned()])
        },
    );

    // 用户在「需要处理」重新选「合并，同名文件覆盖」-> 顺利完成！
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| {
            v.answer_direct_conflict(DirectUiConflictAction::DirMergeOverwrite, window, cx);
        });
    });
    h.wait("重选后完成", |r, _| {
        review_state(r) == Some(DirectJobState::Done)
    });
    assert_eq!(
        h.host_right.read_file("/cfg/app.toml").as_deref(),
        Some(&b"new-app"[..])
    );
    assert_eq!(
        h.host_right.read_file("/cfg/existing.toml").as_deref(),
        Some(&b"keep-me"[..])
    );
}

/// H16（界面）：传输一开始就要有总大小和方向，不能等传完才出现。
#[::gpui::test]
fn review_h16_ui_total_and_direction_are_known_while_transferring(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-rv16-l"),
        InProcServer::start("u80-rv16-r"),
    );
    s_left.root.write("rv16.bin", b"part1");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    *h.host_left.mode.lock().unwrap() = UiFakeMode::HangTransfer;
    h.host_left.put_file("/rv16.bin", b"part1");
    h.click_direct_to_right("rv16.bin");
    h.wait("传输中", |r, _| {
        review_state(r) == Some(DirectJobState::Transferring)
    });
    let (total, has_direction) = h.read(|r, _| {
        let row = &r.transfers[0];
        (
            row.total_bytes,
            row.direct.as_ref().unwrap().direction_used.is_some(),
        )
    });
    // 先收尾再断言：两个直传名额是全进程共用的，挂着不放会拖垮别的测试
    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| {
            let id = v.transfers[0].id;
            v.cancel_transfer(id, cx);
        })
    });
    h.wait("已取消", |r, _| {
        review_state(r) == Some(DirectJobState::Cancelled)
    });
    assert_eq!((total, has_direction), (5, true));
}

/// H16 补充（界面）：rsync 退出码 0 后进入收尾核对时，界面能够真实看到「核对中」状态，核对通过后才进入「已完成」。
#[::gpui::test]
fn h16_ui_verifying_state_is_visible_before_done(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-h16v-l"),
        InProcServer::start("u80-h16v-r"),
    );
    s_left.root.write("verify_me.bin", b"12345678");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    h.host_left.put_file("/verify_me.bin", b"12345678");
    // 准备阶段扫描照常放行；等 rsync 退出 0 的那一刻挂住目标端的收尾核对扫描（零竞态）！
    h.host_left
        .arm_peer_verify_hold_after_rsync
        .store(true, Ordering::SeqCst);

    h.click_direct_to_right("verify_me.bin");
    h.wait("界面真实停在核对中", |r, _| {
        review_state(r) == Some(DirectJobState::Verifying)
    });
    h.read(|r, _| {
        let row = &r.transfers[0];
        let meta = row.direct.as_ref().unwrap();
        assert_eq!(meta.state, DirectJobState::Verifying);
        assert_eq!(
            meta.state_label(),
            crate::i18n::t(DirectUiMsg::StateVerifying)
        );
        assert_eq!(row.total_bytes, 8);
        assert!(meta.direction_used.is_some());
    });

    // 放行收尾核对扫描 -> 进入 Done 并生成人类可读大小摘要
    h.host_right.hold_verify_scan.store(false, Ordering::SeqCst);
    h.wait("核对通过后进入已完成", |r, _| {
        review_state(r) == Some(DirectJobState::Done)
    });
    h.read(|r, _| {
        let sum = r.transfers[0]
            .direct
            .as_ref()
            .and_then(|m| m.verified_summary.as_deref())
            .expect("verified summary");
        assert!(sum.contains("8 B"), "摘要应包含人类可读字节数: {sum}");
    });
}

/// H12.3（界面）：两个完全独立的标签页之间「复制 -> 直传粘贴」，源标签断线与重连时必须自动通知目标标签暂停为 StatusUnknown 并在重连后恢复完成！
#[::gpui::test]
fn h12_3_ui_independent_tabs_direct_paste_source_disconnect_and_reconnect_resumes(
    cx: &mut TestAppContext,
) {
    let _serial = DIRECT_SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let (s_src, s_dst) = (
        InProcServer::start("u80-h123-src"),
        InProcServer::start("u80-h123-dst"),
    );
    s_src.root.write("indep.bin", b"across-tabs");

    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::settings_store::AppSettings::init_for_test(cx);
    });
    let f_src = s_src.factory();
    let f_dst = s_dst.factory();
    let key_src = "deploy@10.20.9.11:22";
    let key_dst = "deploy@10.20.9.12:22";
    direct_route_cache().invalidate_host(key_src);
    direct_route_cache().invalidate_host(key_dst);

    let host_src = UiFakeDirectHost::new(
        key_src,
        "boot-tab-src",
        "10.20.9.11",
        Some(s_src.root.path().to_path_buf()),
    );
    let host_dst = UiFakeDirectHost::new(
        key_dst,
        "boot-tab-dst",
        "10.20.9.12",
        Some(s_dst.root.path().to_path_buf()),
    );
    UiFakeDirectHost::link(&host_src, &host_dst);
    host_src.put_file("/indep.bin", b"across-tabs");

    // 打开两个完全独立的顶级 SftpDemo 视图（既没有 parent_peer，也没有 left_remote 关系！）
    let (tab_src, cx_src) = cx.add_window_view(|window, cx| {
        let mut v = SftpDemo::new_embedded(window, cx, 912_301, Some(f_src), false);
        v.host_label = "tab-src".to_owned();
        v
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let t = tab_src.clone();
        let ready = cx_src.update(|window, cx| {
            t.update(cx, |v, cx| v.poll_events(window, cx));
            t.read(cx).phase == Phase::Ready
        });
        cx_src.run_until_parked();
        if ready {
            break;
        }
        assert!(Instant::now() <= deadline, "tab_src 未就绪");
        std::thread::sleep(Duration::from_millis(12));
    }
    let hs = Arc::clone(&host_src);
    cx_src.update(|_, cx| {
        tab_src.update(cx, |v, _| {
            v.set_test_direct_endpoint(
                hs,
                DirectEndpointSpec {
                    label: "tab-src".to_owned(),
                    saved_host: "10.20.9.11".to_owned(),
                    saved_port: 22,
                    username: "deploy".to_owned(),
                },
            );
        });
    });

    // 在同一个窗口上下文新建第二个独立顶级实体 tab_dst（模拟主窗口里的另一个独立 SFTP 标签！）
    let tab_dst = cx_src.update(|window, cx| {
        cx.new(|cx| {
            let mut v = SftpDemo::new_embedded(window, cx, 912_302, Some(f_dst), false);
            v.host_label = "tab-dst".to_owned();
            v
        })
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let td = tab_dst.clone();
        let ready = cx_src.update(|window, cx| {
            td.update(cx, |v, cx| v.poll_events(window, cx));
            td.read(cx).phase == Phase::Ready
        });
        cx_src.run_until_parked();
        if ready {
            break;
        }
        assert!(Instant::now() <= deadline, "tab_dst 未就绪");
        std::thread::sleep(Duration::from_millis(12));
    }
    let hd = Arc::clone(&host_dst);
    cx_src.update(|_, cx| {
        tab_dst.update(cx, |v, _| {
            v.set_test_direct_endpoint(
                hd,
                DirectEndpointSpec {
                    label: "tab-dst".to_owned(),
                    saved_host: "10.20.9.12".to_owned(),
                    saved_port: 22,
                    username: "deploy".to_owned(),
                },
            );
        });
    });

    // 1. 在独立源标签 tab_src 上点「复制」，在独立目标标签 tab_dst 上点「直传粘贴」
    *host_src.mode.lock().unwrap() = UiFakeMode::HangTransfer;
    cx_src.update(|window, cx| {
        tab_src.update(cx, |v, cx| {
            let entry = v
                .remote
                .rows
                .iter()
                .find(|e| e.name == "indep.bin")
                .expect("indep.bin")
                .clone();
            v.run_menu_action(
                Side::Remote,
                MenuAction::Copy,
                vec![entry],
                false,
                window,
                cx,
            );
        });
        tab_dst.update(cx, |v, cx| {
            v.run_menu_action(
                Side::Remote,
                MenuAction::DirectPaste,
                Vec::new(),
                true,
                window,
                cx,
            );
        });
    });

    let wait_dst = |cx_ref: &mut VisualTestContext, what: &str, pred: fn(&SftpDemo) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let ts = tab_src.clone();
            let td = tab_dst.clone();
            let ok = cx_ref.update(|window, cx| {
                ts.update(cx, |v, cx| v.poll_events(window, cx));
                td.update(cx, |v, cx| v.poll_events(window, cx));
                pred(td.read(cx))
            });
            cx_ref.run_until_parked();
            if ok {
                return;
            }
            assert!(Instant::now() <= deadline, "等待超时：{what}");
            std::thread::sleep(Duration::from_millis(12));
        }
    };

    wait_dst(cx_src, "tab_dst 进入传输中", |d| {
        review_state(d) == Some(DirectJobState::Transferring)
    });

    // 2. 只断开独立源标签 tab_src -> 目标标签 tab_dst 里的任务必须立刻收到通知进入 StatusUnknown！
    host_src.closed.store(true, Ordering::SeqCst);
    cx_src.update(|_, cx| {
        tab_src.update(cx, |v, cx| v.handle_direct_disconnect(cx));
    });
    wait_dst(
        cx_src,
        "源标签断线后 tab_dst 进入状态未知",
        |d| review_state(d) == Some(DirectJobState::StatusUnknown),
    );

    // 3. 只重连独立源标签 tab_src（完全不直接调用 tab_dst）-> tab_dst 里的任务必须被通知自动恢复并完成！
    *host_src.mode.lock().unwrap() = UiFakeMode::Normal;
    host_src.closed.store(false, Ordering::SeqCst);
    let hs2 = Arc::clone(&host_src);
    cx_src.update(|_, cx| {
        tab_src.update(cx, |v, cx| {
            v.set_test_direct_endpoint(
                hs2,
                DirectEndpointSpec {
                    label: "tab-src".to_owned(),
                    saved_host: "10.20.9.11".to_owned(),
                    saved_port: 22,
                    username: "deploy".to_owned(),
                },
            );
            v.notify_direct_endpoint_reconnected(cx);
        });
    });
    wait_dst(
        cx_src,
        "源标签重连后 tab_dst 自动续传完成",
        |d| review_state(d) == Some(DirectJobState::Done),
    );
    assert_eq!(
        host_dst.read_file("/indep.bin").as_deref(),
        Some(&b"across-tabs"[..])
    );
}

/// H13.3（界面）：传输中途失败后点「重试直传」，若此时检测不通过，必须和首次一样弹出列出推/拉两个方向完整原因的对话框（而非只显示第一条原因），且关闭弹窗不会丢掉失败记录。
#[::gpui::test]
fn h13_3_ui_retry_probe_failure_opens_two_direction_unavailable_dialog(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-h133-l"),
        InProcServer::start("u80-h133-r"),
    );
    s_left.root.write("retry_unavail.bin", b"payload");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    h.host_left.put_file("/retry_unavail.bin", b"payload");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::FailMidTransfer;

    h.click_direct_to_right("retry_unavail.bin");
    h.wait("中途传输失败进入需要处理", |r, _| {
        matches!(review_state(r), Some(DirectJobState::NeedsAttention(_)))
    });
    let job_id = h.read(|r, _| r.transfers[0].id);

    // 令双方向免密登录均失效，模拟重试时直传检测不通过
    *h.host_left.mode.lock().unwrap() = UiFakeMode::AuthDenied;
    *h.host_right.mode.lock().unwrap() = UiFakeMode::AuthDenied;
    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.retry_direct_transfer(job_id, cx));
    });
    h.wait(
        "重试检测失败弹出双向无法直传对话框",
        |r, _| matches!(r.dialog, Some(Dialog::DirectUnavailable(_))),
    );
    h.read(|r, _| {
        let Some(Dialog::DirectUnavailable(d)) = &r.dialog else {
            panic!("必须打开 DirectUnavailable 对话框");
        };
        assert!(d.is_retry_after_attempt);
        assert!(!d.push_lines.is_empty(), "推方向原因不能为空");
        assert!(!d.pull_lines.is_empty(), "拉方向原因不能为空");
    });

    // 关闭对话框后，原先的失败记录仍然保留在队列里，不会静默消失
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| v.close_dialog(window, cx));
    });
    h.read(|r, _| {
        assert!(r.dialog.is_none());
        assert_eq!(r.transfers.len(), 1);
    });
}

/// H13.7：「无法直传」原因行由真实的 `classify_ssh_probe_error` + `format_attempts_lines` 生成（中英双语一致，不手写假格式）。
#[test]
fn h13_7_unavailable_lines_come_from_real_probe_classifier() {
    use super::direct_ui::format_attempts_lines;
    use zeeterm_core::sftp::direct_copy::{
        DirectionAttempt, classify_ssh_probe_error, validate_address,
    };

    let push_addr = validate_address("db-1", "10.20.1.12").unwrap();
    let pull_addr = validate_address("web-1", "10.20.1.11").unwrap();
    let push = [DirectionAttempt {
        target: Some(push_addr.display_host_port(22)),
        reason: classify_ssh_probe_error(
            "web-1",
            &push_addr,
            22,
            "deploy",
            "Host key verification failed.\r\n",
        ),
    }];
    let pull = [DirectionAttempt {
        target: Some(pull_addr.display_host_port(22)),
        reason: classify_ssh_probe_error(
            "db-1",
            &pull_addr,
            22,
            "deploy",
            "deploy@10.20.1.11: Permission denied (publickey,password).\r\n",
        ),
    }];
    let push_lines = format_attempts_lines(&push);
    let pull_lines = format_attempts_lines(&pull);
    assert!(push_lines[0].starts_with("10.20.1.12:22: "));
    assert!(push_lines[0].contains("ssh deploy@10.20.1.12"));
    assert!(!push_lines[0].contains("10.20.1.12 (22)"));
    assert!(pull_lines[0].starts_with("10.20.1.11:22: "));
}

// ---- U80 二审复现 ----

/// J5（界面）：还在排队时目标断线又重连，轮到它时要能传，不能停在「状态未知」。
#[::gpui::test]
fn review2_j5_ui_queued_job_survives_a_reconnect_while_waiting(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-rj5-l"),
        InProcServer::start("u80-rj5-r"),
    );
    s_left.root.write("rj5.bin", b"part1");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    h.host_left.put_file("/rj5.bin", b"part1");
    // 两个名额被别的服务器的任务占着
    let held: Vec<_> = (0..2)
        .map(|_| {
            super::direct_ui::direct_semaphore()
                .clone()
                .try_acquire_owned()
                .expect("名额")
        })
        .collect();
    h.click_direct_to_right("rj5.bin");
    h.wait("排队中", |r, _| {
        review_state(r) == Some(DirectJobState::Queued)
    });
    // 旧连接断开（以后一直是断开的），换一条新连接
    let old = Arc::clone(&h.host_right);
    old.closed.store(true, Ordering::SeqCst);
    let right = h.right.clone();
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.handle_direct_disconnect(cx)));
    let fresh = UiFakeDirectHost::new(
        &old.key,
        "boot-db-1",
        "10.20.1.12",
        Some(s_right.root.path().to_path_buf()),
    );
    UiFakeDirectHost::link(&h.host_left, &fresh);
    h.host_right = fresh;
    review_reconnect_right(&mut h);
    drop(held);
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && h.read(|r, _| review_state(r)) != Some(DirectJobState::Done)
    {
        h.wait("推进事件", |_, _| true);
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(h.read(|r, _| review_state(r)), Some(DirectJobState::Done));
}

// ---- J5 与相关界面行为 ----

fn right_spec() -> DirectEndpointSpec {
    DirectEndpointSpec {
        label: "db-1".to_owned(),
        saved_host: "10.20.1.12".to_owned(),
        saved_port: 22,
        username: "deploy".to_owned(),
    }
}

fn hold_both_permits() -> Vec<tokio::sync::OwnedSemaphorePermit> {
    (0..2)
        .map(|_| {
            super::direct_ui::direct_semaphore()
                .clone()
                .try_acquire_owned()
                .expect("名额")
        })
        .collect()
}

/// 放一段时间事件，确认后台不会把状态推走。
fn pump_for(h: &mut DirectDualHarness<'_>, millis: u64) {
    let deadline = Instant::now() + Duration::from_millis(millis);
    while Instant::now() < deadline {
        h.wait("推进事件", |_, _| true);
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn disconnect_right(h: &mut DirectDualHarness<'_>) {
    h.host_right.closed.store(true, Ordering::SeqCst);
    let right = h.right.clone();
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.handle_direct_disconnect(cx)));
}

fn set_right_slot(h: &mut DirectDualHarness<'_>, host: &Arc<UiFakeDirectHost>) {
    let (right, host) = (h.right.clone(), Arc::clone(host));
    h.cx.update(|_, cx| {
        right.update(cx, |v, _| v.set_test_direct_endpoint(host, right_spec()));
    });
}

fn open_with_file<'a>(
    cx: &'a mut TestAppContext,
    s_left: &InProcServer,
    s_right: &InProcServer,
    name: &str,
) -> DirectDualHarness<'a> {
    s_left.root.write(name, b"part1");
    let h = DirectDualHarness::open(cx, s_left, s_right);
    h.host_left.put_file(&format!("/{name}"), b"part1");
    h
}

/// 轮到排队任务时还没重连：停在「状态未知」，之后重连能传完。
#[::gpui::test]
fn j5_ui_queued_job_waits_when_not_reconnected_in_time(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5q-l"),
        InProcServer::start("u80-j5q-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5q.bin");
    let held = hold_both_permits();
    h.click_direct_to_right("j5q.bin");
    h.wait("排队中", |r, _| {
        review_state(r) == Some(DirectJobState::Queued)
    });
    disconnect_right(&mut h);
    drop(held);
    h.wait("轮到了但没连上", |r, _| {
        review_state(r) == Some(DirectJobState::StatusUnknown)
    });
    review_reconnect_right(&mut h);
    h.wait("重连后传完", |r, _| {
        review_state(r) == Some(DirectJobState::Done)
    });
}

/// 重试还没开跑（在排名额）就断线：重连后要接着跑，不能丢。
#[::gpui::test]
fn j5_ui_retry_disconnected_before_it_starts_resumes(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5r-l"),
        InProcServer::start("u80-j5r-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5r.bin");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::FailMidTransfer;
    h.click_direct_to_right("j5r.bin");
    h.wait("先失败一次", |r, _| {
        matches!(review_state(r), Some(DirectJobState::NeedsAttention(_)))
    });
    *h.host_left.mode.lock().unwrap() = UiFakeMode::Normal;
    let held = hold_both_permits();
    let job_id = h.read(|r, _| r.transfers[0].id);
    let right = h.right.clone();
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.retry_direct_transfer(job_id, cx)));
    disconnect_right(&mut h);
    h.wait("状态未知", |r, _| {
        review_state(r) == Some(DirectJobState::StatusUnknown)
    });
    drop(held);
    pump_for(&mut h, 200);
    review_reconnect_right(&mut h);
    h.wait("重连后有结果", |r, _| {
        matches!(
            review_state(r),
            Some(DirectJobState::Done | DirectJobState::NeedsAttention(_))
        )
    });
    assert_eq!(h.read(|r, _| review_state(r)), Some(DirectJobState::Done));
}

/// 槽位换成了别的服务器：排队任务和重连恢复都不会传过去；换回原来的服务器后传完。
#[::gpui::test]
fn j5_ui_never_transfers_to_a_different_server_in_the_same_slot(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5k-l"),
        InProcServer::start("u80-j5k-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5k.bin");
    let held = hold_both_permits();
    h.click_direct_to_right("j5k.bin");
    h.wait("排队中", |r, _| {
        review_state(r) == Some(DirectJobState::Queued)
    });
    let original = Arc::clone(&h.host_right);
    let other = UiFakeDirectHost::new("deploy@db-2:22", "boot-db-2", "10.20.1.13", None);
    UiFakeDirectHost::link(&h.host_left, &other);
    set_right_slot(&mut h, &other);
    drop(held);
    h.wait("当作没连上", |r, _| {
        review_state(r) == Some(DirectJobState::StatusUnknown)
    });
    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| v.resume_unknown_direct_jobs_if_connected(cx));
    });
    pump_for(&mut h, 300);
    assert_eq!(
        h.read(|r, _| review_state(r)),
        Some(DirectJobState::StatusUnknown)
    );
    assert!(!other.fs.lock().unwrap().contains_key("/j5k.bin"));

    UiFakeDirectHost::link(&h.host_left, &original);
    review_reconnect_right(&mut h);
    h.wait("换回原服务器后传完", |r, _| {
        review_state(r) == Some(DirectJobState::Done)
    });
    assert!(!other.fs.lock().unwrap().contains_key("/j5k.bin"));
}

/// 答完同名询问时槽位已是别的服务器：回答不收，面板留着；换回原服务器后再答能传完。
#[::gpui::test]
fn j5_ui_conflict_answer_is_not_sent_to_a_different_server(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5a-l"),
        InProcServer::start("u80-j5a-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5a.bin");
    h.host_right.put_file("/j5a.bin", b"old");
    h.click_direct_to_right("j5a.bin");
    h.wait("询问同名", |r, _| r.front_direct_conflict().is_some());
    let original = Arc::clone(&h.host_right);
    let other = UiFakeDirectHost::new("deploy@db-2:22", "boot-db-2", "10.20.1.13", None);
    UiFakeDirectHost::link(&h.host_left, &other);
    set_right_slot(&mut h, &other);
    let right = h.right.clone();
    let answer = |h: &mut DirectDualHarness<'_>| {
        h.cx.update(|window, cx| {
            right.update(cx, |v, cx| {
                v.answer_direct_conflict(DirectUiConflictAction::FileOverwrite, window, cx)
            });
        });
    };
    answer(&mut h);
    pump_for(&mut h, 300);
    assert!(h.read(|r, _| r.front_direct_conflict().is_some()));
    assert_eq!(h.host_left.rsync_runs.load(Ordering::SeqCst), 0);
    assert!(!other.fs.lock().unwrap().contains_key("/j5a.bin"));

    UiFakeDirectHost::link(&h.host_left, &original);
    set_right_slot(&mut h, &original);
    answer(&mut h);
    h.wait("换回原服务器后传完", |r, _| {
        review_state(r) == Some(DirectJobState::Done)
    });
    assert!(!other.fs.lock().unwrap().contains_key("/j5a.bin"));
}

/// 排队的任务在连不上原服务器时点取消：重连后收尾成「已取消」，不开传。
#[::gpui::test]
fn j5_ui_cancel_queued_job_without_a_connection_ends_cancelled(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5x-l"),
        InProcServer::start("u80-j5x-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5x.bin");
    let held = hold_both_permits();
    h.click_direct_to_right("j5x.bin");
    h.wait("排队中", |r, _| {
        review_state(r) == Some(DirectJobState::Queued)
    });
    let original = Arc::clone(&h.host_right);
    let other = UiFakeDirectHost::new("deploy@db-2:22", "boot-db-2", "10.20.1.13", None);
    UiFakeDirectHost::link(&h.host_left, &other);
    set_right_slot(&mut h, &other);
    let job_id = h.read(|r, _| r.transfers[0].id);
    let right = h.right.clone();
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.cancel_direct_transfer(job_id, cx)));
    drop(held);
    h.wait("挂起等重连", |r, _| {
        review_state(r) == Some(DirectJobState::StatusUnknown)
    });
    UiFakeDirectHost::link(&h.host_left, &original);
    review_reconnect_right(&mut h);
    h.wait("重连后已取消", |r, _| {
        review_state(r) == Some(DirectJobState::Cancelled)
    });
    assert_eq!(h.host_left.rsync_runs.load(Ordering::SeqCst), 0);
    assert!(!original.fs.lock().unwrap().contains_key("/j5x.bin"));
}

/// 重试排到名额时槽位已是别的服务器：挂到「状态未知」，换回原服务器后接着跑。
#[::gpui::test]
fn j5_ui_retry_that_finds_no_connection_waits_for_reconnect(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5t-l"),
        InProcServer::start("u80-j5t-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5t.bin");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::FailMidTransfer;
    h.click_direct_to_right("j5t.bin");
    h.wait("先失败一次", |r, _| {
        matches!(review_state(r), Some(DirectJobState::NeedsAttention(_)))
    });
    *h.host_left.mode.lock().unwrap() = UiFakeMode::Normal;
    let held = hold_both_permits();
    let job_id = h.read(|r, _| r.transfers[0].id);
    let right = h.right.clone();
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.retry_direct_transfer(job_id, cx)));
    let original = Arc::clone(&h.host_right);
    let other = UiFakeDirectHost::new("deploy@db-2:22", "boot-db-2", "10.20.1.13", None);
    UiFakeDirectHost::link(&h.host_left, &other);
    set_right_slot(&mut h, &other);
    drop(held);
    h.wait("当作没连上", |r, _| {
        review_state(r) == Some(DirectJobState::StatusUnknown)
    });
    UiFakeDirectHost::link(&h.host_left, &original);
    review_reconnect_right(&mut h);
    h.wait("换回原服务器后传完", |r, _| {
        review_state(r) == Some(DirectJobState::Done)
    });
    assert!(!other.fs.lock().unwrap().contains_key("/j5t.bin"));
}

/// 排队期间连接换过、旧连接还没断开：轮到它时用现在的连接。
#[::gpui::test]
fn j5_ui_queued_job_uses_the_connection_current_when_it_starts(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5n-l"),
        InProcServer::start("u80-j5n-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5n.bin");
    let held = hold_both_permits();
    h.click_direct_to_right("j5n.bin");
    h.wait("排队中", |r, _| {
        review_state(r) == Some(DirectJobState::Queued)
    });
    let old = Arc::clone(&h.host_right);
    let fresh = UiFakeDirectHost::new(
        &old.key,
        "boot-db-1",
        "10.20.1.12",
        Some(s_right.root.path().to_path_buf()),
    );
    UiFakeDirectHost::link(&h.host_left, &fresh);
    set_right_slot(&mut h, &fresh);
    drop(held);
    h.wait("传完", |r, _| {
        review_state(r) == Some(DirectJobState::Done)
    });
    assert!(fresh.fs.lock().unwrap().contains_key("/j5n.bin"));
    assert!(!old.fs.lock().unwrap().contains_key("/j5n.bin"));
}

/// 新连接先换好，旧连接上的任务随后才停在「状态未知」：直接恢复，不用等下一次重连。
#[::gpui::test]
fn j5_ui_status_unknown_after_the_reconnect_notice_still_resumes(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5e-l"),
        InProcServer::start("u80-j5e-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5e.bin");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::HangTransfer;
    h.click_direct_to_right("j5e.bin");
    h.wait("传输中", |r, _| {
        review_state(r) == Some(DirectJobState::Transferring)
    });
    let old = Arc::clone(&h.host_left);
    let fresh = UiFakeDirectHost::new(
        &old.key,
        "boot-web-1",
        "10.20.1.11",
        Some(s_left.root.path().to_path_buf()),
    );
    fresh.put_file("/j5e.bin", b"part1");
    UiFakeDirectHost::link(&fresh, &h.host_right);
    let (left, host) = (h.left.clone(), Arc::clone(&fresh));
    h.cx.update(|_, cx| {
        left.update(cx, |v, _| {
            v.set_test_direct_endpoint(
                host,
                DirectEndpointSpec {
                    label: "web-1".to_owned(),
                    saved_host: "10.20.1.11".to_owned(),
                    saved_port: 22,
                    username: "deploy".to_owned(),
                },
            );
        });
    });
    old.closed.store(true, Ordering::SeqCst);
    h.wait("自动恢复后传完", |r, _| {
        review_state(r) == Some(DirectJobState::Done)
    });
}

/// 连接没断、开通道失败：停在「需要处理」，不会反复重试。
#[::gpui::test]
fn j5_ui_channel_failure_needs_attention_without_retry_loop(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-j5c-l"),
        InProcServer::start("u80-j5c-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "j5c.bin");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::ChannelFails;
    h.click_direct_to_right("j5c.bin");
    h.wait("需要处理", |r, _| {
        matches!(review_state(r), Some(DirectJobState::NeedsAttention(_)))
    });
    pump_for(&mut h, 300);
    assert!(h.read(|r, _| matches!(review_state(r), Some(DirectJobState::NeedsAttention(_)))));
    assert_eq!(h.host_left.rsync_runs.load(Ordering::SeqCst), 1);
}

/// 传输中就显示已传的文件数，不再一直是 0。
#[::gpui::test]
fn ui_file_count_follows_progress_while_transferring(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-cnt-l"),
        InProcServer::start("u80-cnt-r"),
    );
    s_left.root.write("cnt/1.bin", b"one");
    s_left.root.write("cnt/2.bin", b"two");
    let mut h = DirectDualHarness::open(cx, &s_left, &s_right);
    h.host_left.put_file("/cnt/1.bin", b"one");
    h.host_left.put_file("/cnt/2.bin", b"two");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::HangTransfer;
    h.click_direct_to_right("cnt");
    h.wait("进度里报了第一个文件", |r, _| {
        r.transfers
            .first()
            .is_some_and(|row| row.done_files == 1 && row.total_files == 2)
    });
    let job_id = h.read(|r, _| r.transfers[0].id);
    let right = h.right.clone();
    h.cx.update(|_, cx| right.update(cx, |v, cx| v.cancel_direct_transfer(job_id, cx)));
    h.wait("已取消", |r, _| {
        review_state(r) == Some(DirectJobState::Cancelled)
    });
}

/// 改名后的落位名上已有文件时弹出的面板指的是新名字：「覆盖」不作数。
#[::gpui::test]
fn ui_overwrite_is_ignored_on_a_renamed_destination_prompt(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-ren-l"),
        InProcServer::start("u80-ren-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "ren.bin");
    h.host_right.put_file("/ren.bin", b"original");
    h.host_right.put_file("/taken.bin", b"taken");
    h.click_direct_to_right("ren.bin");
    h.wait("询问同名", |r, _| r.front_direct_conflict().is_some());
    let right = h.right.clone();
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| {
            v.direct_conflict_name_input
                .update(cx, |input, cx| input.set_value("taken.bin", window, cx));
            v.answer_direct_conflict(DirectUiConflictAction::Rename, window, cx);
        });
    });
    h.wait("新名字也有文件，再问一次", |r, _| {
        r.front_direct_conflict()
            .is_some_and(|(_, c, _)| c.renamed_target)
    });
    h.cx.update(|window, cx| {
        right.update(cx, |v, cx| {
            v.answer_direct_conflict(DirectUiConflictAction::FileOverwrite, window, cx)
        });
    });
    assert!(h.read(|r, _| r.front_direct_conflict().is_some()));
    assert_eq!(
        h.read(|r, _| review_state(r).map(|s| matches!(s, DirectJobState::NeedsAttention(_)))),
        Some(true)
    );
    assert_eq!(h.host_left.rsync_runs.load(Ordering::SeqCst), 0);
}

#[::gpui::test]
fn review3_l6_relay_refused_when_busy_keeps_retryable_job(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-l6-l"),
        InProcServer::start("u80-l6-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "l6.bin");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::FailMidTransfer;
    h.click_direct_to_right("l6.bin");
    h.wait("direct failed", |r, _| {
        matches!(review_state(r), Some(DirectJobState::NeedsAttention(_)))
    });
    let id = h.read(|r, _| r.transfers[0].id);
    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| {
            v.switch_direct_to_relay(id, cx);
            assert!(
                v.begin_busy(super::archive_ui::BusyKind::Compress)
                    .is_some()
            );
        });
    });
    h.wait("relay attempt finished or blocked", |r, _| {
        !r.transfers
            .iter()
            .any(|row| row.id == id && row.direct.as_ref().is_some_and(|m| m.switching_to_relay))
    });
    let (job, rows) = h.read(|r, _| (r.direct_jobs.contains_key(&id), r.transfers.len()));
    let copied = s_right.root.exists("l6.bin");
    assert!(job && rows == 1 && !copied);
    // 忙完以后再点一次就能中转过去
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| {
            v.busy = None;
            v.switch_direct_to_relay(id, cx);
        });
    });
    h.wait("relay copied the file", |r, _| {
        !r.direct_jobs.contains_key(&id) && s_right.root.exists("l6.bin")
    });
}

/// 等清理的时候目标断开了：中转没能开始，原来那一行也要留着。
#[::gpui::test]
fn l6_relay_keeps_the_job_when_the_target_disconnects_meanwhile(cx: &mut TestAppContext) {
    let (s_left, s_right) = (
        InProcServer::start("u80-l6d-l"),
        InProcServer::start("u80-l6d-r"),
    );
    let mut h = open_with_file(cx, &s_left, &s_right, "l6d.bin");
    *h.host_left.mode.lock().unwrap() = UiFakeMode::FailMidTransfer;
    h.click_direct_to_right("l6d.bin");
    h.wait("direct failed", |r, _| {
        matches!(review_state(r), Some(DirectJobState::NeedsAttention(_)))
    });
    let id = h.read(|r, _| r.transfers[0].id);
    let right = h.right.clone();
    h.cx.update(|_, cx| {
        right.update(cx, |v, cx| {
            v.switch_direct_to_relay(id, cx);
            *v.direct_endpoint.lock().unwrap() = None;
        });
    });
    h.wait("relay refused", |r, _| {
        r.transfers
            .iter()
            .any(|row| row.id == id && row.direct.as_ref().is_some_and(|m| !m.switching_to_relay))
    });
    assert!(h.read(|r, _| r.direct_jobs.contains_key(&id)));
    assert!(!s_right.root.exists("l6d.bin"));
}
