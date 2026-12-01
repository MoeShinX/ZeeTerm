//! 备用屏滚轮转方向键（alternate scroll，DECSET 1007 / U65）交互测试。
//!
//! 通过 `Recorder`（`SessionBackend::send`）捕获发往远端的真实字节，覆盖：
//! - 备用屏上下滚轮 → `ESC [ A` / `ESC [ B`；
//! - DECCKM（`ESC[?1h`）→ `ESC O A` / `ESC O B`；
//! - `ESC[?1007l` 关闭后不发任何字节；
//! - 鼠标上报优先于 alternate scroll；
//! - 按住 Shift 强制走本地，不发方向键；
//! - 普通屏仍滚本地回滚缓冲，不发方向键；
//! - 单次事件最多发 5 次，不足一行的余数照旧累计；
//! - 备用屏下发方向键不清空已有选区；
//! - 分屏时指针悬停在非聚焦窗格上的实际表现。

use std::sync::{Arc, Mutex, mpsc};

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, ParentElement, PlatformInput, Render,
    ScrollDelta, ScrollEvent, ScrollSource, Styled, TestAppContext, TouchPhase, WindowHandle, div,
    point, px, size,
};
use zeeterm_core::ssh::flow::FlowGate;
use zeeterm_session::{CoreFilter, SessionBackend, SessionCommand, SessionEvent, SessionPump};
use zeeterm_terminal::Size;

use super::{Pane, Selection, Tab, TerminalWorkspace};
use crate::settings_store::AppSettings;
use crate::split_tree::Axis;

struct Recorder {
    writes: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl SessionBackend for Recorder {
    fn send(&mut self, command: SessionCommand) {
        if let SessionCommand::Write(bytes) = command {
            self.writes.lock().expect("writes").push(bytes);
        }
    }
}

struct Host {
    workspace: Entity<TerminalWorkspace>,
}

impl Render for Host {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div().size_full().child(self.workspace.clone())
    }
}

struct Harness {
    window: WindowHandle<Host>,
    workspace: Entity<TerminalWorkspace>,
    writes: Arc<Mutex<Vec<Vec<u8>>>>,
    events: mpsc::Sender<SessionEvent>,
}

fn make_pane(writes: Arc<Mutex<Vec<Vec<u8>>>>) -> (Pane, mpsc::Sender<SessionEvent>) {
    let (events_tx, events_rx) = mpsc::channel();
    let pump = SessionPump::new(
        Size { rows: 10, cols: 40 },
        1_000,
        Arc::new(FlowGate::new()),
        CoreFilter::new(),
        1,
    );
    let pane = Pane::with_parts(pump, Box::new(Recorder { writes }), events_rx, None, None);
    (pane, events_tx)
}

impl Harness {
    fn open(cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let writes = Arc::new(Mutex::new(Vec::new()));
        let (pane, events) = make_pane(Arc::clone(&writes));
        let window = cx.add_window(|window, cx| {
            let workspace = cx.new(|cx| {
                let mut workspace = TerminalWorkspace::new(window, cx, "wheel-test".into());
                workspace.tabs.push(Tab::new("wheel".into(), pane));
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
            writes,
            events,
        };
        cx.simulate_window_resize(window.into(), size(px(800.0), px(500.0)));
        harness.draw(cx);
        harness.draw(cx);
        harness.clear_writes();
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
            .expect("output");
        self.workspace.update(cx, |ws, cx| {
            ws.poll_sessions();
            cx.notify();
        });
        self.draw(cx);
    }

    fn geom(&self, cx: &TestAppContext) -> super::PaneGeom {
        self.workspace.read_with(cx, |ws, _| ws.pane_geom[0])
    }

    fn wheel_at(&self, cx: &mut TestAppContext, x: f32, y: f32, lines: f32, shift: bool) {
        let position = point(px(x), px(y));
        cx.update_window(self.window.into(), |_, window, cx| {
            let modifiers = Modifiers {
                shift,
                ..Default::default()
            };
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position,
                    delta: ScrollDelta::Lines(point(0.0, lines)),
                    modifiers,
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }),
                cx,
            );
        })
        .expect("wheel");
        self.draw(cx);
    }

    fn wheel(&self, cx: &mut TestAppContext, lines: f32, shift: bool) {
        let g = self.geom(cx);
        self.wheel_at(cx, g.left + 20.0, g.top + 20.0, lines, shift);
    }

    fn take_writes(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut *self.writes.lock().expect("writes"))
    }

    fn clear_writes(&self) {
        self.writes.lock().expect("writes").clear();
    }

    fn display_offset(&self, cx: &mut TestAppContext) -> usize {
        self.workspace.read_with(cx, |ws, _| {
            ws.pane().map_or(0, |p| p.pump().display_offset())
        })
    }
}

#[gpui::test]
fn alternate_screen_wheel_sends_cursor_keys_and_respects_decckm(cx: &mut TestAppContext) {
    let h = Harness::open(cx);
    h.feed(cx, "\x1b[?1049halt screen content");
    h.clear_writes();

    // 默认（DECCKM 关）：向上滚 3 行 → 3 次 ESC [ A；向下滚 2 行 → 2 次 ESC [ B。
    h.wheel(cx, 3.0, false);
    assert_eq!(h.take_writes(), vec![b"\x1b[A"; 3]);

    h.wheel(cx, -2.0, false);
    assert_eq!(h.take_writes(), vec![b"\x1b[B"; 2]);

    // 开启 DECCKM（ESC[?1h）→ 改为 ESC O A / ESC O B。
    h.feed(cx, "\x1b[?1h");
    h.clear_writes();

    h.wheel(cx, 2.0, false);
    assert_eq!(h.take_writes(), vec![b"\x1bOA"; 2]);

    h.wheel(cx, -1.0, false);
    assert_eq!(h.take_writes(), vec![b"\x1bOB"]);
}

#[gpui::test]
fn decrst_1007_disables_alternate_scroll(cx: &mut TestAppContext) {
    let h = Harness::open(cx);
    h.feed(cx, "\x1b[?1049h\x1b[?1007lalt screen without 1007");
    h.clear_writes();

    h.wheel(cx, 3.0, false);
    h.wheel(cx, -3.0, false);
    assert!(
        h.take_writes().is_empty(),
        "关闭 DECSET 1007 后滚轮不得发送任何字节"
    );
}

#[gpui::test]
fn mouse_reporting_takes_precedence_over_alternate_scroll(cx: &mut TestAppContext) {
    let h = Harness::open(cx);
    h.feed(cx, "\x1b[?1049h\x1b[?1000h\x1b[?1006h");
    h.clear_writes();

    h.wheel(cx, 2.0, false);
    let sent = h.take_writes();
    assert_eq!(sent.len(), 2);
    for packet in &sent {
        assert!(
            packet.starts_with(b"\x1b[<64;"),
            "开了鼠标上报时仍发 SGR 滚轮上报而不是方向键，实际收到 {packet:?}"
        );
    }
}

#[gpui::test]
fn shift_forces_local_scroll_and_sends_no_cursor_keys(cx: &mut TestAppContext) {
    let h = Harness::open(cx);
    h.feed(cx, "\x1b[?1049halt screen");
    h.clear_writes();

    h.wheel(cx, 3.0, true);
    assert!(
        h.take_writes().is_empty(),
        "按住 Shift 强制走本地，不发方向键"
    );
}

#[gpui::test]
fn normal_screen_still_scrolls_scrollback_and_sends_nothing(cx: &mut TestAppContext) {
    let h = Harness::open(cx);
    let mut text = String::new();
    for i in 0..40 {
        text.push_str(&format!("line {i}\r\n"));
    }
    h.feed(cx, &text);
    h.clear_writes();
    assert_eq!(h.display_offset(cx), 0);

    h.wheel(cx, 3.0, false);
    assert!(h.take_writes().is_empty(), "普通屏不发方向键");
    assert_eq!(h.display_offset(cx), 3, "普通屏照常滚本地回滚缓冲");
}

#[gpui::test]
fn single_wheel_event_is_capped_at_five_and_keeps_selection_and_remainder(cx: &mut TestAppContext) {
    let h = Harness::open(cx);
    h.feed(cx, "\x1b[?1049halt line 1\r\nalt line 2");
    h.clear_writes();

    // 在备用屏上预设一个选区：滚轮发方向键不能清掉选区。
    let sel = Selection {
        alt_screen: true,
        anchor: (0, 0),
        head: (0, 5),
    };
    h.workspace.update(cx, |ws, _| {
        ws.selection = Some(sel);
    });

    // 一次滚很多行（12 行）：最多补 5 次。
    h.wheel(cx, 12.0, false);
    assert_eq!(h.take_writes(), vec![b"\x1b[A"; 5]);
    let kept = h.workspace.read_with(cx, |ws, _| ws.selection);
    assert_eq!(kept, Some(sel), "备用屏滚轮发方向键不得清掉已有选区");

    // 不足一行的余数照旧累计在 wheel_remainder 中。
    h.wheel(cx, 0.4, false);
    assert!(h.take_writes().is_empty());
    h.wheel(cx, 0.4, false);
    assert!(h.take_writes().is_empty());
    h.wheel(cx, 0.4, false);
    assert_eq!(h.take_writes(), vec![b"\x1b[A"]);
}

#[gpui::test]
fn split_pane_wheel_over_unfocused_alt_screen_sends_arrows_to_hovered_pane(
    cx: &mut TestAppContext,
) {
    let h = Harness::open(cx);
    let second_writes = Arc::new(Mutex::new(Vec::new()));
    let (second_pane, second_events) = make_pane(Arc::clone(&second_writes));

    // 左右分屏：窗格 0 保持聚焦（普通屏、不开鼠标上报），窗格 1 非聚焦并进入备用屏 + DECCKM。
    h.workspace.update(cx, |ws, cx| {
        if let Some(tab) = ws.tabs.active_mut() {
            tab.split_active(Axis::X, second_pane);
            tab.active_pane = 0;
        }
        cx.notify();
    });
    h.draw(cx);
    h.draw(cx);

    second_events
        .send(SessionEvent::Data {
            generation: 1,
            bytes: b"\x1b[?1049h\x1b[?1hsecond pane alt".to_vec(),
        })
        .expect("second output");
    h.workspace.update(cx, |ws, cx| {
        ws.poll_sessions();
        cx.notify();
    });
    h.draw(cx);
    h.clear_writes();
    second_writes.lock().expect("writes").clear();

    let second_geom = h.workspace.read_with(cx, |ws, _| ws.pane_geom[1]);
    // 在非聚焦的窗格 1 上滚动：方向键按窗格 1 的 DECCKM 发给窗格 1，聚焦的窗格 0 没收到字节。
    h.wheel_at(
        cx,
        second_geom.left + 20.0,
        second_geom.top + 20.0,
        2.0,
        false,
    );
    assert!(h.take_writes().is_empty(), "聚焦窗格 0 不应收到字节");
    assert_eq!(
        std::mem::take(&mut *second_writes.lock().expect("writes")),
        vec![b"\x1bOA"; 2],
        "非聚焦窗格 1 收到 2 个应用光标上键"
    );
}
