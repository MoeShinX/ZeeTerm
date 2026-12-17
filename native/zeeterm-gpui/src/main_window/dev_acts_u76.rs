//! 调试驱动里 V2-U76（AI 对话自动跟底 + 输入框可见拖动把手）要用的 `act:` 动作。
//! 只在 debug 构建里编进去，用于脱敏截图与交互验收。
//!
//! - `u76_lang:zh|en`：切换界面语言；
//! - `u76_stream_start`：在当前嵌入 AI 面板里发起一条流式回复（不连网、不拉外部进程）；
//! - `u76_stream_chunk:<0..5>`：追加第 n 段流式 Markdown（含代码块），走真实的 `scroll_if_following`；
//! - `u76_wheel_chat:<像素>`：在消息区中心派发真实 `Scroll` 事件（正数向上滚，负数向下滚）；
//! - `u76_hover_grip:on|off`：把鼠标移到输入框拖动把手中心（触发真实悬停加深与 Tooltip）或移开；
//! - `u76_assert_follow:yes|no`：校验当前自动跟底状态与「回到底部」按钮显示状态。

use ::gpui::{
    Modifiers, MouseMoveEvent, PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase,
    Window, point, px,
};
use gpui_kit::*;

use super::MainWindow;
use super::dev_script::{Outcome, log_line};

const KNOWN: &[&str] = &[
    "u76_lang",
    "u76_stream_start",
    "u76_stream_chunk",
    "u76_wheel_chat",
    "u76_hover_grip",
    "u76_assert_follow",
];

const STREAM_CHUNKS: &[&str] = &[
    "下面按步骤分析当前主机的运行状况，并整理只读排查清单：\n\n",
    "### 1. CPU 与系统负载\n\n- 先看最近 1 分钟和 5 分钟平均负载，确认是否由短期突发任务引起。\n- 使用 `vmstat 1 5` 观察 `r`（运行队列）与 `wa`（IO 等待）比例。\n\n",
    "### 2. 只读排查脚本\n\n```bash\n#!/usr/bin/env bash\nset -euo pipefail\nuptime\ndf -h\nfree -m\nps aux --sort=-%cpu | head -n 12\nss -tlnp\n```\n\n",
    "### 3. 内存与缓存水位\n\n- 重点看 `available` 而不是 `free`，页缓存会在需要时自动回收。\n- 检查 `dmesg -T | grep -i oom` 确认近期没有触发过 OOM Killer。\n\n",
    "### 4. 网络连接与端口状态\n\n- 汇总 `ESTABLISHED`、`TIME_WAIT` 与 `CLOSE_WAIT` 数量，排查连接泄漏。\n- 对比核心服务的监听地址与上游超时日志。\n\n",
    "### 5. 磁盘与日志滚动\n\n- 用 `du -sh /var/log/*` 排查异常膨胀的日志文件。\n- 以上命令均为只读检查，确认根因后再执行变更。\n",
];

pub fn is_known(name: &str) -> bool {
    KNOWN.contains(&name)
}

pub(super) fn run(
    this: &mut MainWindow,
    spec: &str,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> Option<Result<Outcome, String>> {
    let (name, rest) = spec.split_once(':').unwrap_or((spec, ""));
    if !is_known(name) {
        return None;
    }
    Some(run_inner(this, name, rest, window, cx))
}

fn run_inner(
    this: &mut MainWindow,
    name: &str,
    rest: &str,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> Result<Outcome, String> {
    if name == "u76_lang" {
        let lang = match rest {
            "zh" => crate::i18n::Lang::Zh,
            "en" => crate::i18n::Lang::En,
            _ => return Err("u76_lang 只能是 zh 或 en".to_owned()),
        };
        crate::i18n::set(lang, cx);
        cx.notify();
        return Ok(Outcome::Done);
    }

    let chat = this
        .docks
        .ai
        .clone()
        .ok_or_else(|| "AI 面板还没打开".to_owned())?;

    match name {
        "u76_stream_start" => {
            chat.update(cx, |chat, cx| {
                chat.dev_stream_start("请分析服务器负载并给出只读排查脚本", cx);
            });
            Ok(Outcome::Done)
        }
        "u76_stream_chunk" => {
            let idx: usize = rest
                .parse()
                .map_err(|_| "u76_stream_chunk 需要 0..5 的索引".to_owned())?;
            let chunk = STREAM_CHUNKS
                .get(idx)
                .ok_or_else(|| format!("chunk 索引越界：{idx}"))?;
            chat.update(cx, |chat, cx| {
                chat.dev_stream_delta(chunk, cx);
            });
            Ok(Outcome::Done)
        }
        "u76_wheel_chat" => {
            let delta_y: f32 = rest
                .parse()
                .map_err(|_| "u76_wheel_chat 需要像素数字".to_owned())?;
            let bounds = chat.read_with(cx, |chat, _| chat.dev_scroll_bounds());
            if f32::from(bounds.size.height) <= 1.0 {
                return Ok(Outcome::Pending);
            }
            let position = bounds.center();
            window.defer(cx, move |window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position,
                        delta: ScrollDelta::Pixels(point(px(0.0), px(delta_y))),
                        modifiers: Modifiers::default(),
                        touch_phase: TouchPhase::Moved,
                        source: ScrollSource::Pointer,
                    }),
                    cx,
                );
            });
            Ok(Outcome::Done)
        }
        "u76_hover_grip" => {
            let position = match rest {
                "on" => {
                    let Some(bounds) = chat.read_with(cx, |chat, _| chat.dev_resize_grip_bounds())
                    else {
                        return Ok(Outcome::Pending);
                    };
                    bounds.center()
                }
                "off" => point(px(12.0), px(12.0)),
                _ => return Err("u76_hover_grip 只能是 on 或 off".to_owned()),
            };
            window.defer(cx, move |window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
            });
            Ok(Outcome::Done)
        }
        "u76_assert_follow" => {
            let want = match rest {
                "yes" => true,
                "no" => false,
                _ => return Err("u76_assert_follow 只能是 yes 或 no".to_owned()),
            };
            let (following, show_btn, off, max) =
                chat.read_with(cx, |chat, _| chat.dev_follow_state());
            let gap = (off + max).abs();
            log_line(
                &crate::dev_hooks::var("ZEETERM_MAIN_LOG").map(std::path::PathBuf::from),
                &format!(
                    "u76_follow following={following} show_btn={show_btn} off={off:.1} max={max:.1} gap={gap:.1}"
                ),
            );
            if following != want {
                return Err(format!(
                    "expected following={want}, got {following} (gap={gap:.1})"
                ));
            }
            if want && gap > 2.0 {
                return Err(format!("expected pinned at bottom, got gap={gap:.1}"));
            }
            if !want && !show_btn {
                return Err("expected back-to-bottom button visible when scrolled up".to_owned());
            }
            Ok(Outcome::Done)
        }
        _ => Err(format!("未知动作：{name}")),
    }
}
