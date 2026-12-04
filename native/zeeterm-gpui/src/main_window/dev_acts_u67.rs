//! 调试驱动里 V2-U67（快速连接对话框的「保存到主机库」）要用的 `act:` 动作。只在 debug 构建里编进去。
//! 打开对话框、填密码、确认、查库里的主机，复用已有的动作（`vault_enter`、`set:quick.password`、`confirm`、
//! `u59_assert_hosts`、`u59_assert_host`）；这里只补对话框独有的几个：
//!
//! - `u67_quick_save:on|off`：勾上 / 取消「保存到主机库」（和点勾选框同一个方法）；
//! - `u67_quick_name:<文字>`：往名称框里填字；
//! - `u67_assert_quick:on|off:<名称框里的字>`：对话框开着，勾选状态和名称框内容对；
//! - `u67_assert_target:<规范地址>`：对话框里传下来的是这个规范写法；
//! - `u67_assert_quick_error:yes|no`：对话框里现在有没有错误提示；
//! - `u67_assert_saved:<名称>:<地址>:<端口>:<用户名>:yes|no`：库里有这台未分组的密码认证主机，最后一项是它有没有独占的「<名称> 的密码」；
//! - `u67_assert_focus:password|name|other`：键盘焦点现在在哪个输入框（`other` = 两个都不在，比如在勾选框上）。

use ::gpui::Window;
use gpui_kit::*;

use super::MainWindow;
use super::dev_script::Outcome;
use super::modal::Modal;

const KNOWN: &[&str] = &[
    "u67_quick_save",
    "u67_quick_name",
    "u67_assert_quick",
    "u67_assert_target",
    "u67_assert_quick_error",
    "u67_assert_focus",
    "u67_assert_saved",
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

fn check(ok: bool, what: impl FnOnce() -> String) -> Result<Outcome, String> {
    if ok {
        Ok(Outcome::Done)
    } else {
        Err(format!("断言没有成立：{}", what()))
    }
}

fn run_inner(
    this: &mut MainWindow,
    name: &str,
    rest: &str,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> Result<Outcome, String> {
    if name == "u67_assert_saved" {
        return assert_saved(this, rest);
    }
    let Some(Modal::Quick(dialog)) = &this.modal else {
        return Err("快速连接的密码对话框现在没开着".to_owned());
    };
    match name {
        "u67_quick_save" => {
            let save = match rest {
                "on" => true,
                "off" => false,
                _ => return Err("u67_quick_save:on|off".to_owned()),
            };
            this.quick_save_toggle(save, cx);
            Ok(Outcome::Done)
        }
        "u67_quick_name" => {
            let text = rest.to_owned();
            dialog
                .name
                .clone()
                .update(cx, |state, cx| state.set_value(text, window, cx));
            Ok(Outcome::Done)
        }
        "u67_assert_quick" => {
            // 名称里可能有冒号（IPv6），所以只拆第一个冒号。
            let (save, typed) = rest.split_once(':').unwrap_or((rest, ""));
            let have_name = dialog.name.read(cx).value().to_string();
            check(dialog.save == (save == "on") && have_name == typed, || {
                format!("勾选 {}，名称框「{have_name}」", dialog.save)
            })
        }
        "u67_assert_target" => check(dialog.target == rest, || {
            format!("传下来的地址是 {}", dialog.target)
        }),
        "u67_assert_quick_error" => {
            let has = dialog.error.is_some();
            check(has == (rest == "yes"), || format!("错误提示：{has}"))
        }
        "u67_assert_focus" => {
            let on_password = dialog.password.read(cx).focus_handle(cx).is_focused(window);
            let on_name = dialog.name.read(cx).focus_handle(cx).is_focused(window);
            let at = match (on_password, on_name) {
                (true, _) => "password",
                (_, true) => "name",
                _ => "other",
            };
            check(at == rest, || format!("焦点在 {at}"))
        }
        _ => Err("不认识的 u67 动作".to_owned()),
    }
}

fn assert_saved(this: &MainWindow, rest: &str) -> Result<Outcome, String> {
    // 地址可能是 IPv6（带冒号），所以名称以外的三段从右往左拆。
    let all: Vec<&str> = rest.rsplitn(4, ':').collect();
    let [with_password, user, port, head] = all[..] else {
        return Err("u67_assert_saved:<名称>:<地址>:<端口>:<用户名>:yes|no".to_owned());
    };
    let (name, address) = head.split_once(':').ok_or("缺少地址")?;
    let Some(host) = this.store.hosts().iter().find(|host| host.name == name) else {
        return Err(format!("库里没有叫 {name} 的主机"));
    };
    let password_name = this
        .store
        .identities()
        .iter()
        .find(|item| Some(item.id) == host.identity_id)
        .map(|item| (item.name.clone(), item.has_secret));
    let want_password = with_password == "yes";
    let password_ok = match &password_name {
        Some((identity, has_secret)) => {
            want_password && *has_secret && *identity == format!("{name} 的密码")
        }
        None => !want_password,
    };
    check(
        host.host == address
            && host.port.to_string() == port
            && host.username == user
            && host.group_id.is_none()
            && host.auth_method == zeeterm_core::model::AuthMethod::Password
            && password_ok,
        || {
            format!(
                "{name}：{}@{}:{} 分组 {:?} 密码 {password_name:?}",
                host.username, host.host, host.port, host.group_id
            )
        },
    )
}
