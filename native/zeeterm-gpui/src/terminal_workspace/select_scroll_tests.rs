//! 终端拖选到文字区边缘外自动滚动的交互测试（U63 / issue #23）。
//!
//! 沿用 `gutter_tests.rs` 的 `Harness`（真实 `TerminalWorkspace`、真实 `SessionPump`、真实 GPUI
//! 窗口事件分发）。headless `TestAppContext` 不自动推进真实渲染循环的 `on_next_frame`，
//! 所以用 `select_scroll_tick` 手动按帧推进时间并验证每帧的滚动、选区延伸和停止条件。

use super::{Pane, Tab, TerminalWorkspace};
use crate::settings_store::AppSettings;
use gpui::{
    AppContext as _, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, PlatformInput, Render, Styled, TestAppContext, WindowHandle, div,
    point, px, size,
};
use std::sync::{Arc, Mutex, mpsc};
use zeeterm_core::ssh::flow::FlowGate;
use zeeterm_session::{CoreFilter, SessionBackend, SessionCommand, SessionEvent, SessionPump};
use zeeterm_terminal::Size;

struct NoopBackend;

impl SessionBackend for NoopBackend {
    fn send(&mut self, _command: SessionCommand) {}
}

struct Host {
    workspace: Entity<TerminalWorkspace>,
}

impl Render for Host {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        // 留出顶部 60px 与底部 60px 空间（模拟标签栏与状态栏/窗口边缘），让测试能把指针拖到文字区上下沿之外仍在窗口内。
        div()
            .size_full()
            .pt(px(60.0))
            .pb(px(60.0))
            .child(self.workspace.clone())
    }
}

struct Harness {
    window: WindowHandle<Host>,
    workspace: Entity<TerminalWorkspace>,
    events: mpsc::Sender<SessionEvent>,
    second_events: Arc<Mutex<Option<mpsc::Sender<SessionEvent>>>>,
}

impl Harness {
    fn open(cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let (events_tx, events) = mpsc::channel();
        let window = cx.add_window(|window, cx| {
            let workspace = cx.new(|cx| {
                let mut workspace = TerminalWorkspace::new(window, cx, "select-scroll-test".into());
                let pump = SessionPump::new(
                    Size { rows: 10, cols: 40 },
                    1_000,
                    Arc::new(FlowGate::new()),
                    CoreFilter::new(),
                    1,
                );
                let pane = Pane::with_parts(pump, Box::new(NoopBackend), events, None, None);
                workspace.tabs.push(Tab::new("autoscroll".into(), pane));
                workspace
            });
            Host { workspace }
        });
        let workspace = window
            .read_with(cx, |host, _| host.workspace.clone())
            .expect("host");
        let harness = Self {
            window,
            workspace,
            events: events_tx,
            second_events: Arc::new(Mutex::new(None)),
        };
        cx.simulate_window_resize(window.into(), size(px(800.0), px(420.0)));
        harness.draw(cx);
        harness.draw(cx);
        harness
    }

    fn draw(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .expect("draw");
    }

    fn feed(&self, cx: &mut TestAppContext, text: &str) {
        self.events
            .send(SessionEvent::Data {
                generation: 1,
                bytes: text.as_bytes().to_vec(),
            })
            .expect("feed");
        self.workspace.update(cx, |ws, cx| {
            ws.poll_sessions();
            cx.notify();
        });
        self.draw(cx);
    }

    fn feed_numbered_lines(&self, cx: &mut TestAppContext, count: usize) {
        let mut buf = String::new();
        for i in 0..count {
            buf.push_str(&format!("line-{i:04}\r\n"));
        }
        self.feed(cx, &buf);
    }

    fn scroll_active(&self, cx: &mut TestAppContext, delta: i32) {
        self.workspace.update(cx, |ws, cx| {
            let pane = ws.pane_mut().expect("pane");
            pane.pump_mut().scroll(delta);
            pane.refresh();
            cx.notify();
        });
        self.draw(cx);
    }

    fn mouse_down(&self, cx: &mut TestAppContext, x: f32, y: f32) {
        cx.update_window(self.window.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(x), px(y)),
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
        })
        .expect("mouse_down");
        self.draw(cx);
    }

    fn mouse_move(&self, cx: &mut TestAppContext, x: f32, y: f32, left_pressed: bool) {
        cx.update_window(self.window.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(x), px(y)),
                    pressed_button: left_pressed.then_some(MouseButton::Left),
                    modifiers: Default::default(),
                }),
                cx,
            );
        })
        .expect("mouse_move");
        self.draw(cx);
    }

    fn mouse_up(&self, cx: &mut TestAppContext, x: f32, y: f32) {
        cx.update_window(self.window.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: point(px(x), px(y)),
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })
        .expect("mouse_up");
        self.draw(cx);
    }

    fn tick(&self, cx: &mut TestAppContext, x: f32, y: f32, dt: f32) -> bool {
        let more = self.workspace.update(cx, |ws, cx| {
            ws.select_scroll_tick(point(px(x), px(y)), dt, cx)
        });
        self.draw(cx);
        more
    }

    fn text_bounds(&self, cx: &TestAppContext) -> (f32, f32, f32, f32) {
        self.workspace.read_with(cx, |ws, _| {
            let geom = ws.pane_geom[0];
            let rows = ws.pane().expect("pane").snapshot.size.rows;
            (
                geom.left,
                geom.top,
                geom.top + rows as f32 * ws.cell_height,
                ws.cell_height,
            )
        })
    }

    fn scroll_state(&self, cx: &TestAppContext) -> (usize, usize) {
        self.workspace.read_with(cx, |ws, _| {
            let pane = ws.pane().expect("pane");
            (pane.pump().display_offset(), pane.pump().history_size())
        })
    }

    fn selection_lines(&self, cx: &TestAppContext) -> Option<(u64, u64)> {
        self.workspace
            .read_with(cx, |ws, _| ws.selection.map(|s| (s.anchor.0, s.head.0)))
    }

    fn autoscroll_active(&self, cx: &TestAppContext) -> bool {
        self.workspace
            .read_with(cx, |ws, _| ws.select_scroll.is_active())
    }

    fn add_split_pane(&self, cx: &mut TestAppContext) {
        let (tx, rx) = mpsc::channel();
        *self.second_events.lock().expect("second_events") = Some(tx.clone());
        self.workspace.update(cx, |ws, cx| {
            let pump = SessionPump::new(
                Size { rows: 10, cols: 40 },
                1_000,
                Arc::new(FlowGate::new()),
                CoreFilter::new(),
                1,
            );
            let pane = Pane::with_parts(pump, Box::new(NoopBackend), rx, None, None);
            let new_id = pane.id;
            let tab = ws.tabs.active_mut().expect("tab");
            let first_id = tab.panes[0].id;
            tab.panes.push(pane);
            assert!(tab.tree.split_pane(
                first_id,
                new_id,
                crate::split_tree::next_split_id(),
                crate::split_tree::Axis::X,
            ));
            tab.active_pane = 0;
            cx.notify();
        });
        self.draw(cx);
        self.draw(cx);
        let mut buf = String::new();
        for i in 0..60 {
            buf.push_str(&format!("right-{i:04}\r\n"));
        }
        tx.send(SessionEvent::Data {
            generation: 1,
            bytes: buf.into_bytes(),
        })
        .expect("feed right");
        self.workspace.update(cx, |ws, cx| {
            ws.poll_sessions();
            cx.notify();
        });
        self.draw(cx);
    }
}

#[gpui::test]
fn drag_below_bottom_scrolls_down_extends_selection_and_returning_inside_stops(
    cx: &mut TestAppContext,
) {
    let harness = Harness::open(cx);
    harness.feed_numbered_lines(cx, 80);
    harness.scroll_active(cx, 30);
    let (offset_before, history) = harness.scroll_state(cx);
    assert!(history >= 40 && offset_before == 30);

    let (left, top, bottom, cell_h) = harness.text_bounds(cx);
    let x = left + 24.0;
    let start_y = top + cell_h * 2.5;
    let below_y = bottom + cell_h * 2.0;

    harness.mouse_down(cx, x, start_y);
    harness.mouse_move(cx, x, below_y, true);
    assert!(harness.autoscroll_active(cx));
    let initial_sel = harness.selection_lines(cx).expect("selection started");

    for _ in 0..6 {
        let more = harness.tick(cx, x, below_y, 0.04);
        assert!(more);
    }
    let (offset_after, _) = harness.scroll_state(cx);
    let extended_sel = harness.selection_lines(cx).expect("selection extended");
    assert!(
        offset_after < offset_before,
        "往下拖出下沿应减小 display_offset：{offset_before} -> {offset_after}"
    );
    assert!(
        extended_sel.1 > initial_sel.1,
        "滚动后选区终点绝对行号应增大：{initial_sel:?} -> {extended_sel:?}"
    );

    // 指针移回文字区内部：立刻停止滚动，再推几帧不再动。
    harness.mouse_move(cx, x, start_y, true);
    assert!(!harness.autoscroll_active(cx));
    for _ in 0..4 {
        assert!(!harness.tick(cx, x, start_y, 0.04));
    }
    assert_eq!(harness.scroll_state(cx).0, offset_after);
}

#[gpui::test]
fn drag_above_top_from_first_row_into_padding_scrolls_to_top_and_stays_there_on_release(
    cx: &mut TestAppContext,
) {
    let harness = Harness::open(cx);
    harness.feed_numbered_lines(cx, 60);
    let (offset0, history) = harness.scroll_state(cx);
    assert_eq!(offset0, 0);
    assert!(history > 20);

    let (left, top, _, _) = harness.text_bounds(cx);
    let x = left + 20.0;
    // 在第一行按下、不换列直接往上拖进 8px 内边距：虽未跨格也应起选并触发自动滚动。
    harness.mouse_down(cx, x, top + 3.0);
    harness.mouse_move(cx, x, top - 4.0, true);
    assert!(
        harness.selection_lines(cx).is_some(),
        "从第一行拖进上内边距应建立选区"
    );
    assert!(harness.autoscroll_active(cx));

    // 拉到更靠上（比如标签栏区域）加速滚到回滚顶部。
    let far_above_y = (top - 50.0).max(5.0);
    harness.mouse_move(cx, x, far_above_y, true);
    let mut frames = 0;
    while harness.tick(cx, x, far_above_y, 0.05) {
        frames += 1;
        assert!(frames < 200, "应在有限帧内滚到回滚顶部");
    }
    let (offset_top, history_after) = harness.scroll_state(cx);
    assert_eq!(offset_top, history_after);
    assert!(!harness.autoscroll_active(cx));
    let sel = harness.selection_lines(cx).expect("selection");
    assert_eq!(sel.0, 0, "滚到回滚顶部后选区起点应到达第 0 绝对行");

    // 在终端外的标签栏松手：停止拖选，且不自动跳回底部。
    harness.mouse_up(cx, x, far_above_y);
    assert_eq!(harness.scroll_state(cx).0, history_after);
    assert!(!harness.workspace.read_with(cx, |ws, _| ws.selecting));
}

#[gpui::test]
fn press_and_hold_during_output_creates_no_selection_and_does_not_scroll(cx: &mut TestAppContext) {
    let harness = Harness::open(cx);
    harness.feed_numbered_lines(cx, 40);
    assert_eq!(harness.scroll_state(cx).0, 0);
    let top_before = harness
        .workspace
        .read_with(cx, |ws, _| ws.pane().expect("pane").snapshot.top_abs_line);

    let (left, top, _, cell_h) = harness.text_bounds(cx);
    let x = left + 16.0;
    let y = top + cell_h * 2.5;
    harness.mouse_down(cx, x, y);

    // 按住不动期间终端持续输出滚屏：绝不建立选区、绝不启动自动滚动，视口仍停在实时底部。
    harness.feed_numbered_lines(cx, 15);
    let top_after = harness
        .workspace
        .read_with(cx, |ws, _| ws.pane().expect("pane").snapshot.top_abs_line);
    assert!(top_after > top_before, "远端持续输出应推进绝对行号");
    assert_eq!(harness.selection_lines(cx), None);
    assert!(!harness.autoscroll_active(cx));
    assert!(!harness.tick(cx, x, y, 0.05));
    assert_eq!(harness.scroll_state(cx).0, 0);

    harness.mouse_up(cx, x, y);
    assert_eq!(harness.selection_lines(cx), None);
}

#[gpui::test]
fn mouse_up_outside_terminal_stops_autoscroll_immediately(cx: &mut TestAppContext) {
    let harness = Harness::open(cx);
    harness.feed_numbered_lines(cx, 60);
    harness.scroll_active(cx, 20);
    let (left, top, _, cell_h) = harness.text_bounds(cx);
    let x = left + 20.0;
    let above_y = (top - 30.0).max(4.0);

    harness.mouse_down(cx, x, top + cell_h * 2.0);
    harness.mouse_move(cx, x, above_y, true);
    assert!(harness.autoscroll_active(cx));
    assert!(harness.tick(cx, x, above_y, 0.05));
    let offset_mid = harness.scroll_state(cx).0;
    assert!(offset_mid > 20);

    // 在终端外部松手：窗口级 Capture 监听立刻结束拖选并停滚。
    harness.mouse_up(cx, x, above_y);
    assert!(!harness.autoscroll_active(cx));
    assert!(!harness.tick(cx, x, above_y, 0.05));
    assert_eq!(harness.scroll_state(cx).0, offset_mid);
}

#[gpui::test]
fn split_panes_only_scroll_the_pane_where_selection_started(cx: &mut TestAppContext) {
    let harness = Harness::open(cx);
    harness.feed_numbered_lines(cx, 60);
    harness.add_split_pane(cx);

    let (left, top, _, cell_h) = harness.text_bounds(cx);
    let x = left + 16.0;
    let above_y = (top - 30.0).max(4.0);

    harness.mouse_down(cx, x, top + cell_h * 2.0);
    harness.mouse_move(cx, x, above_y, true);
    for _ in 0..4 {
        let _ = harness.tick(cx, x, above_y, 0.05);
    }

    let (left_offset, right_offset) = harness.workspace.read_with(cx, |ws, _| {
        let tab = ws.tabs.active().expect("tab");
        (
            tab.panes[0].pump().display_offset(),
            tab.panes[1].pump().display_offset(),
        )
    });
    assert!(left_offset > 0, "起选窗格应已往上滚动");
    assert_eq!(right_offset, 0, "分屏中的另一个窗格绝不能被跟着滚");
}
