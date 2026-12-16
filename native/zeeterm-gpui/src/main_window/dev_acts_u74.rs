//! 调试驱动里 U74（ZMODEM 提示卡片 / 进度浮层 / 传完提示符截图）用的 `act:` 动作。只在 debug 构建里编进去。

use ::gpui::Window;
use gpui_kit::*;

use super::MainWindow;
use super::dev_script::Outcome;
use super::nav::MainView;

const KNOWN: &[&str] = &["u74_zmodem", "u74_lang"];

pub fn is_known(name: &str) -> bool {
    KNOWN.contains(&name)
}

pub(super) fn run(
    this: &mut MainWindow,
    spec: &str,
    _window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> Option<Result<Outcome, String>> {
    let (name, rest) = spec.split_once(':').unwrap_or((spec, ""));
    if !is_known(name) {
        return None;
    }
    Some(match name {
        "u74_zmodem" => {
            if rest == "open" {
                this.nav.view = MainView::Terminal;
            }
            let res = this
                .workspace
                .update(cx, |ws, cx| ws.debug_u74_zmodem(rest, cx));
            cx.notify();
            res.map(|()| Outcome::Done)
        }
        "u74_lang" => {
            let lang = match rest {
                "zh" => crate::i18n::Lang::Zh,
                "en" => crate::i18n::Lang::En,
                other => return Some(Err(format!("u74_lang 只接受 zh|en，收到 {other}"))),
            };
            crate::i18n::set(lang, cx);
            cx.notify();
            Ok(Outcome::Done)
        }
        _ => Err("不认识的 u74 动作".to_owned()),
    })
}
