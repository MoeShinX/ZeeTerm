//! V2-U53：文件列表和传输队列之间拖动条的窗口测试。真的画出文件视图，用模拟的鼠标走一遍：
//! 没拖过时队列还是按内容、最高 224；往上 / 往下拖、拖到最低收起、双击恢复默认；
//! 高度存本机设置；窗口变矮时按列表优先夹取；点头部展开 / 收起照旧。
//!
//! 要一个独立的数据目录（视图启动时读设置库，松手时写）：没设 `ZEETERM_DATA_DIR` 就跳过并打印原因。
//! 不连任何服务器：主机 7 在测试库里不存在，视图连接失败，只关心下半部的布局。
//! 不写 `use super::*`：父模块 glob 进来的 `gpui_kit::test` 会盖掉内置的 `#[test]`。

use std::sync::{Mutex, MutexGuard};

use ::gpui::{
    AppContext as _, Modifiers, MouseButton, MouseDownEvent, TestAppContext, VisualTestContext,
    WindowHandle, point, px, size,
};

use super::SftpDemo;
use super::queue_height::{self, CONTENT_MIN, LIST_MIN, NATURAL_MAX};
use super::queue_resize::{self, QueueBody};
use crate::settings_store::AppSettings;

/// 几个测试共用同一个设置库里的这一项，串行跑。
static STATE: Mutex<()> = Mutex::new(());

struct Harness {
    window: WindowHandle<SftpDemo>,
}

impl Harness {
    fn open(cx: &mut TestAppContext) -> Option<(MutexGuard<'static, ()>, Self)> {
        if std::env::var_os("ZEETERM_DATA_DIR").is_none() {
            eprintln!("跳过传输队列拖动条的窗口测试：需要 ZEETERM_DATA_DIR 指向独立数据目录");
            return None;
        }
        let guard = STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 从「没拖过」开始。
        let db = crate::host_db::open_database().expect("库");
        queue_height::save(&db, None).expect("写");
        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let window = cx.add_window(|window, cx| SftpDemo::new_embedded(window, cx, 7, None, true));
        let harness = Self { window };
        harness.draw(cx);
        harness.draw(cx);
        Some((guard, harness))
    }

    fn draw(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .expect("draw");
    }

    fn vcx(&self, cx: &mut TestAppContext) -> VisualTestContext {
        VisualTestContext::from_window(self.window.into(), cx)
    }

    fn read<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&SftpDemo) -> R) -> R {
        self.window.read_with(cx, |view, _| f(view)).expect("view")
    }

    fn with<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut SftpDemo, &mut ::gpui::Context<SftpDemo>) -> R,
    ) -> R {
        self.window
            .update(cx, |view, _, cx| f(view, cx))
            .expect("view")
    }

    /// 队列内容区现在画出来多高（画面量到的）。
    fn content(&self, cx: &mut TestAppContext) -> f32 {
        self.read(cx, |view| view.queue_content_height.get())
    }

    fn list(&self, cx: &mut TestAppContext) -> f32 {
        self.read(cx, |view| view.list_height.get())
    }

    /// 在拖动条上按下，挪 `dy`（负 = 往上），松手。
    fn drag(&self, cx: &mut TestAppContext, dy: f32) {
        let mut vcx = self.vcx(cx);
        let start = vcx
            .debug_bounds("sftp-queue-resize")
            .expect("拖动条")
            .center();
        vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        self.draw(cx);
        let mut vcx = self.vcx(cx);
        let window_height = vcx.update(|window, _| f32::from(window.viewport_size().height));
        let moved = point(
            start.x,
            px((f32::from(start.y) + dy).clamp(2.0, window_height - 2.0)),
        );
        vcx.simulate_mouse_move(moved, MouseButton::Left, Modifiers::none());
        self.draw(cx);
        self.draw(cx);
        let mut vcx = self.vcx(cx);
        vcx.simulate_mouse_up(moved, MouseButton::Left, Modifiers::none());
        self.draw(cx);
        self.draw(cx);
    }

    fn saved() -> Option<f32> {
        queue_resize::load_saved()
    }
}

/// 回归：没拖过的视图队列内容区还是按内容、最高 224，设置里没有值。
#[gpui::test]
fn an_untouched_queue_keeps_its_natural_height(cx: &mut TestAppContext) {
    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    assert_eq!(h.read(cx, |v| v.queue_shown()), (true, QueueBody::Natural));
    let natural = h.content(cx);
    assert!(
        natural > 0.0 && natural <= NATURAL_MAX,
        "空队列按内容，不超过 224：{natural}"
    );
    assert_eq!(Harness::saved(), None);
}

/// 回归：点队列头部照旧展开 / 收起；点一下拖动条（没拖动）什么都不改。
#[gpui::test]
fn the_header_still_toggles_and_a_bare_click_on_the_handle_changes_nothing(
    cx: &mut TestAppContext,
) {
    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    let mut vcx = h.vcx(cx);
    let header = vcx
        .debug_bounds("sftp-queue-toggle")
        .expect("头部")
        .center();
    vcx.simulate_click(header, Modifiers::none());
    h.draw(cx);
    assert!(!h.read(cx, |v| v.queue_open), "收起");
    assert_eq!(h.content(cx), 0.0, "收起后没有内容区");
    let mut vcx = h.vcx(cx);
    let header = vcx
        .debug_bounds("sftp-queue-toggle")
        .expect("头部")
        .center();
    vcx.simulate_click(header, Modifiers::none());
    h.draw(cx);
    assert!(h.read(cx, |v| v.queue_open), "再点展开");

    let mut vcx = h.vcx(cx);
    let handle = vcx
        .debug_bounds("sftp-queue-resize")
        .expect("拖动条")
        .center();
    vcx.simulate_click(handle, Modifiers::none());
    h.draw(cx);
    assert!(h.read(cx, |v| v.queue_open));
    assert_eq!(h.read(cx, |v| v.queue_height), None);
    assert_eq!(Harness::saved(), None);
}

#[gpui::test]
fn dragging_up_makes_the_queue_taller_and_the_list_shorter_and_remembers_it(
    cx: &mut TestAppContext,
) {
    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    let (content0, list0) = (h.content(cx), h.list(cx));
    h.drag(cx, -100.0);
    let want = queue_height::clamp_content(content0 + 100.0, list0 + content0);
    let stored = h.read(cx, |v| v.queue_height).expect("拖过了");
    assert!((stored - want).abs() <= 2.0, "存的 {stored}，预期约 {want}");
    assert_eq!(Harness::saved(), Some(stored), "松手写进设置");
    // 固定高度：任务再少也是这么高；列表相应变矮，两者之和不变。
    h.draw(cx);
    let (content1, list1) = (h.content(cx), h.list(cx));
    assert!(
        (content1 - stored).abs() <= 1.0,
        "内容区 {content1}，存的 {stored}"
    );
    assert!(list1 < list0, "列表变矮：{list0} -> {list1}");
    assert!(
        ((content1 + list1) - (content0 + list0)).abs() <= 2.0,
        "总高度不变"
    );
    assert!(h.read(cx, |v| v.queue_open));
}

#[gpui::test]
fn dragging_down_shrinks_the_queue_but_never_below_the_minimum_until_it_collapses(
    cx: &mut TestAppContext,
) {
    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    h.drag(cx, -150.0);
    let tall = h.read(cx, |v| v.queue_height).expect("拖过了");
    h.drag(cx, 60.0);
    let shorter = h.read(cx, |v| v.queue_height).expect("还在");
    assert!(shorter < tall, "{tall} -> {shorter}");
    assert!(shorter >= CONTENT_MIN);
    // 一直拖到窗口最底：收起，高度仍是拖之前那个（不记 0）。
    h.drag(cx, 5000.0);
    assert!(!h.read(cx, |v| v.queue_open), "拖到最低收起");
    assert_eq!(h.read(cx, |v| v.queue_height), Some(shorter));
    assert_eq!(Harness::saved(), Some(shorter));
    assert_eq!(h.content(cx), 0.0);
    // 收起时往上拖：先展开，再按拖到的位置定高度。
    h.drag(cx, -120.0);
    assert!(h.read(cx, |v| v.queue_open), "往上拖会展开");
    let reopened = h.read(cx, |v| v.queue_height).expect("有值");
    assert!(reopened >= CONTENT_MIN);
    assert!(h.content(cx) > 0.0);
}

#[gpui::test]
fn double_clicking_the_handle_restores_the_default(cx: &mut TestAppContext) {
    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    h.drag(cx, -150.0);
    assert!(h.read(cx, |v| v.queue_height).is_some());
    h.with(cx, |view, cx| {
        let event = MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.0), px(10.0)),
            modifiers: Modifiers::none(),
            click_count: 2,
            first_mouse: false,
        };
        view.queue_drag_start(&event, cx);
    });
    h.draw(cx);
    h.draw(cx);
    assert_eq!(h.read(cx, |v| v.queue_height), None);
    assert_eq!(Harness::saved(), None, "设置里回到没拖过");
    assert!(h.read(cx, |v| v.queue_drag.is_none()), "双击不开始拖动");
    assert_eq!(h.read(cx, |v| v.queue_shown()), (true, QueueBody::Natural));
}

/// 窗口 / 面板变矮：固定高度自动夹取，文件列表不被挤没、也不溢出。
#[gpui::test]
fn a_short_window_clamps_the_fixed_height_and_keeps_the_list(cx: &mut TestAppContext) {
    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    // 存一个很大的值（比如在大屏上拖出来的）。
    h.with(cx, |view, cx| {
        view.queue_height = Some(900.0);
        cx.notify();
    });
    for height in [900.0, 600.0, 450.0, 380.0] {
        cx.simulate_window_resize(h.window.into(), size(px(520.0), px(height)));
        for _ in 0..4 {
            h.draw(cx);
        }
        let (content, list) = (h.content(cx), h.list(cx));
        assert!(
            list >= LIST_MIN - 1.0,
            "窗口 {height}：列表 {list} 不能小于 {LIST_MIN}"
        );
        assert!(content <= 900.0);
        assert!(
            content + list <= height,
            "窗口 {height}：内容区 {content} + 列表 {list} 溢出"
        );
    }
    // 设置里的值不因为窗口矮就被改掉。
    assert_eq!(h.read(cx, |v| v.queue_height), Some(900.0));
}

/// 另一个视图（右侧停靠 / 左侧边栏 / 文件窗口 / 标签）拖过之后，这个视图在心跳里跟着换。
#[gpui::test]
fn another_view_dragging_updates_this_one(cx: &mut TestAppContext) {
    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    assert_eq!(h.read(cx, |v| v.queue_height), None);
    // 模拟别的视图松手：写库 + 代数加一（走它自己的写入口）。
    let other = cx.add_window(|window, cx| SftpDemo::new_embedded(window, cx, 7, None, false));
    other
        .update(cx, |view, _, cx| {
            let event_state = queue_height::QueueState {
                open: true,
                stored: Some(210.0),
            };
            view.queue_height = None;
            view.apply_queue_state(event_state, cx);
        })
        .expect("other");
    h.with(cx, |view, _| {
        assert!(view.refresh_shared_queue_height(), "发现代数变了，重读");
    });
    assert_eq!(h.read(cx, |v| v.queue_height), Some(210.0));
    // 再调一次：没有新变化。
    h.with(cx, |view, _| assert!(!view.refresh_shared_queue_height()));
}

/// 源码层面的回归：没拖过时的老写法（224 上限、头部 30 高、窄栏排法）原样还在。
#[test]
fn the_untouched_path_keeps_the_old_layout_code() {
    let source = include_str!("view.rs");
    let code = source.split("#[cfg(test)]").next().unwrap_or(source);
    assert!(code.contains(".when(fixed.is_none(), |d| d.max_h(px(224.0)))"));
    assert!(code.contains(".h(px(30.0))"));
    assert!(code.contains("let narrow = queue_narrow(dock, self.view_width.get());"));
    assert!(code.contains("Button::new(\"sftp-clear-finished\")"));
    assert_eq!(NATURAL_MAX, 224.0);
}

/// 审核修复（V2-U54）：矮窗口里队列内容区只能显示一点点（比最小值还矮）时拖动，存下来的仍是合格的值
/// （不小于最小高度，读设置时不会被当成坏值丢掉），重开后还在；窗口变高后按想要的高度显示。
#[gpui::test]
fn dragging_in_a_short_window_stores_a_valid_height_that_a_tall_window_then_shows(
    cx: &mut TestAppContext,
) {
    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    // 矮窗口：文件列表留 120 之后，队列内容区只剩不到最小高度的一点点。
    let height = 230.0;
    cx.simulate_window_resize(h.window.into(), size(px(520.0), px(height)));
    for _ in 0..4 {
        h.draw(cx);
    }
    let room = h.content(cx) + h.list(cx);
    let shown = queue_height::max_content(room);
    assert!(
        (1.0..CONTENT_MIN).contains(&shown),
        "窗口 {height} 的可用高度 {room} 要让内容区最多显示 {shown}（应在 1 到 {CONTENT_MIN} 之间）"
    );
    h.drag(cx, -40.0);
    let stored = h.read(cx, |v| v.queue_height).expect("拖过了");
    assert!(
        stored >= CONTENT_MIN,
        "存了 {stored}，窗口 {height}，当时显示 {shown}"
    );
    assert_eq!(Harness::saved(), Some(stored), "读设置时原样读回");
    // 窗口变高：按存的（想要的）高度显示。
    cx.simulate_window_resize(h.window.into(), size(px(520.0), px(900.0)));
    for _ in 0..4 {
        h.draw(cx);
    }
    assert!(
        (h.content(cx) - stored).abs() <= 1.0,
        "{} vs {stored}",
        h.content(cx)
    );
}

fn sample_transfer(
    id: u64,
    name: &str,
    state: zeeterm_core::sftp::transfer::TransferState,
    done_bytes: u64,
    total_bytes: u64,
) -> super::TransferRow {
    let mut row = super::TransferRow::new(
        id,
        name.to_owned(),
        zeeterm_core::sftp::transfer::Direction::Download,
        None,
        format!("/srv/{name}"),
        format!("C:\\tmp\\{name}"),
    );
    row.state = state;
    row.done_files = 1;
    row.total_files = 1;
    row.done_bytes = done_bytes;
    row.total_bytes = total_bytes;
    if row.state.is_terminal() {
        row.finished = Some(std::time::Instant::now());
    }
    row
}

/// U78 窗口测试：历史行点一下展开、再点收起；点「清除历史」只清历史且不触发展开。
#[gpui::test]
fn history_row_toggles_and_clear_button_does_not_toggle_history(cx: &mut TestAppContext) {
    use zeeterm_core::sftp::transfer::TransferState;

    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    h.with(cx, |view, cx| {
        view.transfers.push(sample_transfer(
            101,
            "done-a.tar.gz",
            TransferState::Done,
            1024,
            1024,
        ));
        view.transfers.push(sample_transfer(
            102,
            "failed-b.bin",
            TransferState::Failed("network reset".into()),
            200,
            1024,
        ));
        cx.notify();
    });
    h.draw(cx);
    h.draw(cx);

    // 默认收起：不画历史行内部条目。
    assert!(!h.read(cx, |v| v.queue_history_open));
    {
        let mut vcx = h.vcx(cx);
        assert!(vcx.debug_bounds("sftp-xfer-101").is_none());
        assert!(vcx.debug_bounds("sftp-xfer-102").is_some());
    }

    // 点历史行展开，再点收起。
    {
        let mut vcx = h.vcx(cx);
        let pos = vcx
            .debug_bounds("sftp-queue-history-toggle")
            .expect("历史行")
            .center();
        vcx.simulate_click(pos, Modifiers::none());
    }
    h.draw(cx);
    assert!(h.read(cx, |v| v.queue_history_open));
    assert!(h.vcx(cx).debug_bounds("sftp-xfer-101").is_some());

    {
        let mut vcx = h.vcx(cx);
        let pos = vcx
            .debug_bounds("sftp-queue-history-toggle")
            .expect("历史行")
            .center();
        vcx.simulate_click(pos, Modifiers::none());
    }
    h.draw(cx);
    assert!(!h.read(cx, |v| v.queue_history_open));

    // 收起状态下点「清除历史」：清掉历史项、保留失败项，并且不能把历史组翻开。
    {
        let mut vcx = h.vcx(cx);
        let clear = vcx
            .debug_bounds("sftp-clear-finished")
            .expect("清除按钮")
            .center();
        vcx.simulate_click(clear, Modifiers::none());
    }
    h.draw(cx);
    assert!(!h.read(cx, |v| v.queue_history_open));
    let remaining: Vec<u64> = h.read(cx, |v| v.transfers.iter().map(|r| r.id).collect());
    assert_eq!(remaining, vec![102], "失败行留着，已完成历史清掉");
}

/// U78 窗口测试：行因为状态变化重排后，按钮仍按任务号 `row.id` 绑定，不会错点到别的任务。
#[gpui::test]
fn row_buttons_stay_bound_to_task_id_after_reordering(cx: &mut TestAppContext) {
    use zeeterm_core::sftp::transfer::TransferState;

    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    h.with(cx, |view, cx| {
        view.transfers.push(sample_transfer(
            201,
            "first.bin",
            TransferState::Failed("err-1".into()),
            10,
            100,
        ));
        view.transfers.push(sample_transfer(
            202,
            "second.bin",
            TransferState::Running,
            50,
            100,
        ));
        cx.notify();
    });
    h.draw(cx);
    h.draw(cx);

    // 初始顺序：201 (Failed, 需要处理) 在 202 (Running, 进行中) 上面。
    let y201_before = f32::from(
        h.vcx(cx)
            .debug_bounds("sftp-xfer-201")
            .expect("201")
            .origin
            .y,
    );
    let y202_before = f32::from(
        h.vcx(cx)
            .debug_bounds("sftp-xfer-202")
            .expect("202")
            .origin
            .y,
    );
    assert!(y201_before < y202_before);

    // 状态反转：201 变成 Running，202 变成 Failed；画出来的顺序翻转，202 上移到第 0 行。
    h.with(cx, |view, cx| {
        view.transfers[0].state = TransferState::Running;
        view.transfers[1].state = TransferState::Failed("err-2".into());
        cx.notify();
    });
    h.draw(cx);
    h.draw(cx);

    let y201_after = f32::from(
        h.vcx(cx)
            .debug_bounds("sftp-xfer-201")
            .expect("201")
            .origin
            .y,
    );
    let y202_after = f32::from(
        h.vcx(cx)
            .debug_bounds("sftp-xfer-202")
            .expect("202")
            .origin
            .y,
    );
    assert!(y202_after < y201_after, "重排后失败的 202 排在上面");

    // 点击 202 的「移除」按钮（id 为 xfer-remove-202）：清掉的必须是 202，201 完好保留。
    {
        let mut vcx = h.vcx(cx);
        let btn = vcx
            .debug_bounds("xfer-remove-202")
            .expect("202 移除按钮")
            .center();
        vcx.simulate_click(btn, Modifiers::none());
    }
    h.draw(cx);
    let remaining: Vec<u64> = h.read(cx, |v| v.transfers.iter().map(|r| r.id).collect());
    assert_eq!(remaining, vec![201]);
}

/// U78 补充 1 C.2：独立文件窗口缩到最窄 640px 时，队列行内按钮不超出窗口右边界。
#[gpui::test]
fn standalone_queue_row_does_not_overflow_at_640px_width(cx: &mut TestAppContext) {
    use zeeterm_core::sftp::transfer::TransferState;

    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    cx.simulate_window_resize(h.window.into(), size(px(640.0), px(700.0)));
    h.with(cx, |view, cx| {
        view.dock = false;
        let mut row = sample_transfer(
            301,
            "very-long-archive-name-for-narrow-standalone-window-check.tar.gz",
            TransferState::Running,
            994_000_000,
            1_460_000_000,
        );
        row.speed_bps = 4_200_000;
        row.eta_secs = Some(111);
        view.transfers.push(row);
        cx.notify();
    });
    for _ in 0..4 {
        h.draw(cx);
    }
    let mut vcx = h.vcx(cx);
    let row_bounds = vcx.debug_bounds("sftp-xfer-301").expect("行");
    let cancel_bounds = vcx.debug_bounds("xfer-cancel-301").expect("取消按钮");
    assert!(
        f32::from(cancel_bounds.right()) <= f32::from(row_bounds.right()) + 1.0,
        "640px 窗口里取消按钮右沿 {:?} 不能超出所在行右沿 {:?}",
        cancel_bounds.right(),
        row_bounds.right()
    );
    assert!(
        f32::from(cancel_bounds.right()) <= 640.0,
        "640px 窗口里取消按钮不能溢出窗口：{:?}",
        cancel_bounds.right()
    );
}

/// U78 补充 1 A.2（界面）：点了取消后立即锁住暂停/继续/取消，终态或重试后再恢复。
#[gpui::test]
fn cancelling_row_locks_pause_resume_and_cancel_until_terminal(cx: &mut TestAppContext) {
    use zeeterm_core::sftp::transfer::TransferState;

    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    h.with(cx, |view, cx| {
        view.transfers.push(sample_transfer(
            401,
            "archive.tar.gz",
            TransferState::Paused,
            20,
            100,
        ));
        view.transfers[0].cancelling = true;
        view.status = "before-click".to_owned();
        cx.notify();
    });
    h.draw(cx);
    h.draw(cx);

    // cancelling 为 true 时，继续和取消按钮已禁用，点击不触发任何状态栏动作。
    {
        let mut vcx = h.vcx(cx);
        let resume_btn = vcx
            .debug_bounds("xfer-resume-401")
            .expect("继续按钮")
            .center();
        vcx.simulate_click(resume_btn, Modifiers::none());
        let cancel_btn = vcx
            .debug_bounds("xfer-cancel-401")
            .expect("取消按钮")
            .center();
        vcx.simulate_click(cancel_btn, Modifiers::none());
    }
    h.draw(cx);
    assert!(h.read(cx, |v| v.transfers[0].cancelling));
    assert_eq!(h.read(cx, |v| v.status.clone()), "before-click");

    // 收到终态后清除 cancelling 标记。
    h.with(cx, |view, cx| {
        view.transfers[0].apply(&zeeterm_core::sftp::transfer::ProgressReport {
            id: 401,
            direction: zeeterm_core::sftp::transfer::Direction::Download,
            state: TransferState::Cancelled,
            total_files: 1,
            done_files: 0,
            skipped_files: 0,
            skipped_bytes: 0,
            total_bytes: 100,
            done_bytes: 20,
            speed_bps: 0,
            eta_secs: None,
            current: None,
            landed_target: None,
            notes: Vec::new(),
        });
        cx.notify();
    });
    h.draw(cx);
    assert!(!h.read(cx, |v| v.transfers[0].cancelling));
    assert_eq!(
        h.read(cx, |v| v.transfers[0].state.clone()),
        TransferState::Cancelled
    );
}

/// U78 窄边栏（180px）：表头统计区有足够空间显示「进行中 1 · 失败 1」，不会被标题挤成单个字。
#[gpui::test]
fn narrow_sidebar_header_gives_stats_enough_room_at_180px(cx: &mut TestAppContext) {
    use zeeterm_core::sftp::transfer::TransferState;

    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    cx.simulate_window_resize(h.window.into(), size(px(180.0), px(700.0)));
    h.with(cx, |view, cx| {
        view.dock = true;
        view.transfers.push(sample_transfer(
            501,
            "running.bin",
            TransferState::Running,
            40,
            100,
        ));
        view.transfers.push(sample_transfer(
            502,
            "failed.bin",
            TransferState::Failed("io error".into()),
            0,
            100,
        ));
        cx.notify();
    });
    for _ in 0..4 {
        h.draw(cx);
    }
    let mut vcx = h.vcx(cx);
    let header = vcx.debug_bounds("sftp-queue-toggle").expect("表头");
    let stats = vcx.debug_bounds("sftp-queue-header-stats").expect("计数");
    assert!(
        f32::from(stats.size.width) >= 60.0,
        "180px 窄栏表头计数宽度过窄：{:?}",
        stats.size.width
    );
    assert!(
        f32::from(stats.right()) <= f32::from(header.right()) + 1.0,
        "计数右沿 {:?} 不能超出表头 {:?}",
        stats.right(),
        header.right()
    );
}

/// U78 返工 R1：停靠 180/320/360/420 与独立窗口 640、中英文下，历史行左侧所有内容
/// （摘要、跳过提示、最近文件名）的右沿绝不超过清除按钮的左沿，且按钮不溢出所在行。
#[gpui::test]
fn history_header_content_never_overlaps_clear_button_across_widths(cx: &mut TestAppContext) {
    use zeeterm_core::sftp::transfer::TransferState;

    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    h.with(cx, |view, cx| {
        view.transfers.push(sample_transfer(
            601,
            "app-bundle-1.1.8.tar.gz",
            TransferState::Done,
            362_000_000,
            362_000_000,
        ));
        let mut skipped_dir = sample_transfer(
            602,
            "config-bundle",
            TransferState::Done,
            48_000_000,
            60_000_000,
        );
        skipped_dir.total_files = 14;
        skipped_dir.done_files = 14;
        skipped_dir.skipped_files = 1;
        skipped_dir.skipped_bytes = 12_000_000;
        skipped_dir.skipped_notes = 1;
        view.transfers.push(skipped_dir);
        view.transfers.push(sample_transfer(
            603,
            "old-log.tar.gz",
            TransferState::Cancelled,
            4_000_000,
            90_000_000,
        ));
        view.transfers.push(sample_transfer(
            604,
            "README.md",
            TransferState::Skipped,
            0,
            12_400,
        ));
        cx.notify();
    });

    for lang in [crate::i18n::Lang::Zh, crate::i18n::Lang::En] {
        crate::i18n::with_test_lang(lang, || {
            for (dock, width) in [
                (true, 180.0_f32),
                (true, 320.0),
                (true, 360.0),
                (true, 420.0),
                (false, 640.0),
            ] {
                cx.simulate_window_resize(h.window.into(), size(px(width), px(700.0)));
                h.with(cx, |view, cx| {
                    view.dock = dock;
                    cx.notify();
                });
                for _ in 0..4 {
                    h.draw(cx);
                }
                let mut vcx = h.vcx(cx);
                let clear = vcx
                    .debug_bounds("sftp-clear-finished")
                    .expect("清除历史按钮");
                let clear_left = f32::from(clear.left());
                let clear_right = f32::from(clear.right());
                assert!(
                    clear_right <= width + 1.0,
                    "{lang:?} dock={dock} width={width}: 清除按钮右沿 {clear_right} 超出窗口"
                );
                let summary = vcx
                    .debug_bounds("sftp-history-summary")
                    .expect("历史摘要文字");
                assert!(
                    f32::from(summary.right()) <= clear_left + 1.0,
                    "{lang:?} dock={dock} width={width}: 历史摘要右沿 {} 超过清除按钮左沿 {clear_left}",
                    f32::from(summary.right())
                );
                if let Some(skipped) = vcx.debug_bounds("sftp-history-skipped") {
                    assert!(
                        f32::from(skipped.right()) <= clear_left + 1.0,
                        "{lang:?} dock={dock} width={width}: 跳过提示右沿 {} 超过清除按钮左沿 {clear_left}",
                        f32::from(skipped.right())
                    );
                }
                if let Some(recent) = vcx.debug_bounds("sftp-history-recent") {
                    assert!(
                        f32::from(recent.right()) <= clear_left + 1.0,
                        "{lang:?} dock={dock} width={width}: 最近文件名右沿 {} 超过清除按钮左沿 {clear_left}",
                        f32::from(recent.right())
                    );
                }
            }
        });
    }
}

/// U78 返工 R2：停靠 180/320/360/420 与独立窗口 640、中英文下，活跃行（失败/进行中/大小未知/
/// 等待重连/排队）和展开后的历史行（普通/目录+跳过/已取消）的文件名宽度至少 40px，且按钮不溢出所在行。
#[gpui::test]
fn queue_row_names_stay_readable_across_widths_and_languages(cx: &mut TestAppContext) {
    use zeeterm_core::sftp::transfer::TransferState;

    let Some((_guard, h)) = Harness::open(cx) else {
        return;
    };
    h.with(cx, |view, cx| {
        // 放高队列区，确保所有行都画出来，能拿到实际 bounds。
        view.queue_height = Some(620.0);
        view.queue_history_open = true;

        // 失败
        view.transfers.push(sample_transfer(
            701,
            "db-snapshot.sql.gz",
            TransferState::Failed("Permission denied".into()),
            12_400_000,
            84_000_000,
        ));
        // 进行中（带总字节）
        view.transfers.push(sample_transfer(
            702,
            "server-pkg-2.4.tar.gz",
            TransferState::Running,
            994_000_000,
            1_460_000_000,
        ));
        // 进行中（大小未知：total_bytes = 0）
        view.transfers.push(sample_transfer(
            703,
            "stream-export.log",
            TransferState::Running,
            5_120_000,
            0,
        ));
        // 等待重连
        view.transfers.push(sample_transfer(
            704,
            "reconnecting-backup.tar",
            TransferState::WaitingReconnect,
            120_000_000,
            500_000_000,
        ));
        // 排队中
        view.transfers.push(sample_transfer(
            705,
            "worker-image.tar",
            TransferState::Queued,
            0,
            412_000_000,
        ));
        // 历史：普通下载完成
        view.transfers.push(sample_transfer(
            706,
            "app-bundle-1.1.8.tar.gz",
            TransferState::Done,
            362_000_000,
            362_000_000,
        ));
        // 历史：目录完成且带跳过标记
        let mut skipped_dir = sample_transfer(
            707,
            "config-bundle",
            TransferState::Done,
            48_000_000,
            60_000_000,
        );
        skipped_dir.total_files = 14;
        skipped_dir.done_files = 14;
        skipped_dir.skipped_files = 1;
        skipped_dir.skipped_bytes = 12_000_000;
        skipped_dir.skipped_notes = 1;
        view.transfers.push(skipped_dir);
        // 历史：已取消
        view.transfers.push(sample_transfer(
            708,
            "old-log.tar.gz",
            TransferState::Cancelled,
            4_000_000,
            90_000_000,
        ));
        cx.notify();
    });

    for lang in [crate::i18n::Lang::Zh, crate::i18n::Lang::En] {
        crate::i18n::with_test_lang(lang, || {
            for (dock, width) in [
                (true, 180.0_f32),
                (true, 320.0),
                (true, 360.0),
                (true, 420.0),
                (false, 640.0),
            ] {
                cx.simulate_window_resize(h.window.into(), size(px(width), px(900.0)));
                h.with(cx, |view, cx| {
                    view.dock = dock;
                    cx.notify();
                });
                for _ in 0..4 {
                    h.draw(cx);
                }
                let mut vcx = h.vcx(cx);
                let rows: &[(u64, &'static str, &'static str, &[&'static str])] = &[
                    (
                        701,
                        "sftp-xfer-701",
                        "xfer-name-701",
                        &["xfer-retry-701", "xfer-remove-701"],
                    ),
                    (
                        702,
                        "sftp-xfer-702",
                        "xfer-name-702",
                        &["xfer-pause-702", "xfer-cancel-702"],
                    ),
                    (
                        703,
                        "sftp-xfer-703",
                        "xfer-name-703",
                        &["xfer-pause-703", "xfer-cancel-703"],
                    ),
                    (704, "sftp-xfer-704", "xfer-name-704", &["xfer-cancel-704"]),
                    (
                        705,
                        "sftp-xfer-705",
                        "xfer-name-705",
                        &["xfer-pause-705", "xfer-cancel-705"],
                    ),
                    (
                        706,
                        "sftp-xfer-706",
                        "xfer-name-706",
                        &["xfer-open-folder-706", "xfer-detail-toggle-706"],
                    ),
                    (
                        707,
                        "sftp-xfer-707",
                        "xfer-name-707",
                        &["xfer-open-folder-707", "xfer-detail-toggle-707"],
                    ),
                    (
                        708,
                        "sftp-xfer-708",
                        "xfer-name-708",
                        &["xfer-retry-708", "xfer-detail-toggle-708"],
                    ),
                ];
                for &(id, row_sel, name_sel, btns) in rows {
                    let row_bounds = vcx.debug_bounds(row_sel).unwrap_or_else(|| {
                        panic!("{lang:?} dock={dock} width={width}: 找不到行 {id}")
                    });
                    let name_bounds = vcx.debug_bounds(name_sel).unwrap_or_else(|| {
                        panic!("{lang:?} dock={dock} width={width}: 找不到文件名 {id}")
                    });
                    assert!(
                        f32::from(name_bounds.size.width) >= 40.0,
                        "{lang:?} dock={dock} width={width} id={id}: 文件名宽度仅 {}px (< 40px)",
                        f32::from(name_bounds.size.width)
                    );
                    for &btn_sel in btns {
                        if let Some(btn) = vcx.debug_bounds(btn_sel) {
                            assert!(
                                f32::from(btn.right()) <= f32::from(row_bounds.right()) + 1.0,
                                "{lang:?} dock={dock} width={width} id={id} btn={btn_sel}: 右沿 {} 超出行右沿 {}",
                                f32::from(btn.right()),
                                f32::from(row_bounds.right())
                            );
                        }
                    }
                }
            }
        });
    }
}
