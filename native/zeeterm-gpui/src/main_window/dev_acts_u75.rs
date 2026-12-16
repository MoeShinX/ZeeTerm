//! 调试驱动里 U75（文件面板「在终端中打开此目录」）演示与脱敏截图用的 `act:` 动作。
//! 只在 debug 构建里编译，不进 release。

use ::gpui::Window;
use gpui_kit::*;

use super::MainWindow;
use super::dev_script::Outcome;
use super::nav::MainView;
use crate::i18n::Lang;
use crate::sftp::SftpDemo;

const KNOWN: &[&str] = &[
    "u75_setup",
    "u75_cd",
    "u75_cd_pwd",
    "u75_top_refuse",
    "u75_lang",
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

const DEMO_HOST_ID: i64 = 9075;

fn run_inner(
    this: &mut MainWindow,
    name: &str,
    rest: &str,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> Result<Outcome, String> {
    match name {
        "u75_setup" => {
            this.workspace.update(cx, |ws, cx| {
                ws.dev_u75_host_tab(DEMO_HOST_ID, "demo-host", b"deploy@demo-host:~$ ", cx);
            });
            let active_tab = this.workspace.read(cx).active_tab_id();
            let view = cx.new(|cx| SftpDemo::new_embedded(window, cx, DEMO_HOST_ID, None, true));
            view.update(cx, |v, cx| v.toggle_local_pane(true, cx));
            this.docks.sftp.insert(DEMO_HOST_ID, view);
            if let Some(tab_id) = active_tab {
                this.docks.set_sftp_open_for(tab_id, true);
            }
            this.docks.active_sftp = None;
            this.docks.active_editor = None;
            this.show_view(MainView::Terminal, window, cx);
            this.sync_docks(window, cx);
            cx.notify();
            Ok(Outcome::Done)
        }
        "u75_cd" => {
            let Some(view) = this.docks.sftp.get(&DEMO_HOST_ID).cloned() else {
                return Err("u75_setup 还没执行".to_owned());
            };
            view.update(cx, |v, cx| v.dev_trigger_open_in_terminal(cx));
            cx.notify();
            Ok(Outcome::Done)
        }
        "u75_cd_pwd" => {
            let Some(view) = this.docks.sftp.get(&DEMO_HOST_ID).cloned() else {
                return Err("u75_setup 还没执行".to_owned());
            };
            let cwd = view.read(cx).remote_cwd().to_owned();
            // 离线演示窗格没有真实远端 shell，将切目录后的提示符与 pwd 回显补齐供脱敏截图展示。
            let echo = format!(
                "\x1b[2J\x1b[Hdeploy@demo-host:~$ cd -- '{cwd}'\r\ndeploy@demo-host:{cwd}$ pwd\r\n{cwd}\r\ndeploy@demo-host:{cwd}$ "
            );
            this.workspace.update(cx, |ws, cx| {
                ws.dev_feed_active(echo.as_bytes(), cx);
            });
            cx.notify();
            Ok(Outcome::Done)
        }
        "u75_top_refuse" => {
            let Some(view) = this.docks.sftp.get(&DEMO_HOST_ID).cloned() else {
                return Err("u75_setup 还没执行".to_owned());
            };
            let top_screen = concat!(
                "\x1b[?1049h\x1b[2J\x1b[H",
                "top - 18:30:00 up 12 days,  1 user,  load average: 0.08, 0.05, 0.01\r\n",
                "Tasks: 112 total,   1 running, 111 sleeping,   0 stopped,   0 zombie\r\n",
                "%Cpu(s):  0.3 us,  0.2 sy,  0.0 ni, 99.5 id,  0.0 wa,  0.0 hi,  0.0 si\r\n",
                "MiB Mem :   7952.4 total,   5120.1 free,   1240.3 used,   1592.0 buff/cache\r\n\r\n",
                "    PID USER      PR  NI    VIRT    RES    SHR S  %CPU  %MEM     TIME+ COMMAND\r\n",
                "      1 root      20   0  168420  12340   8912 S   0.0   0.2   0:04.12 systemd\r\n",
                "   1042 deploy    20   0   14280   4212   3320 R   0.3   0.1   0:00.05 top\r\n"
            );
            this.workspace.update(cx, |ws, cx| {
                ws.dev_feed_active(top_screen.as_bytes(), cx);
            });
            // 同步状态并触发真实点击路径：应被 alt_screen 拦截并在状态栏给出提示，不往终端写字。
            this.sync_docks(window, cx);
            view.update(cx, |v, cx| v.dev_trigger_open_in_terminal(cx));
            cx.notify();
            Ok(Outcome::Done)
        }
        "u75_lang" => {
            let lang = match rest {
                "zh" => Lang::Zh,
                "en" => Lang::En,
                _ => return Err("u75_lang:zh|en".to_owned()),
            };
            crate::i18n::set(lang, cx);
            cx.notify();
            Ok(Outcome::Done)
        }
        _ => Err("不认识的 u75 动作".to_owned()),
    }
}
