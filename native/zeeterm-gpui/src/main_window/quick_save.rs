//! 快速连接对话框的「保存到主机库」：把「勾选 + 名称 + 解析出的地址 + 密码」变成和正式主机表单
//! 一样的保存计划（[`SavePlan`]）。
//!
//! 不另写一套往 `hosts` 表插数据的代码：这里只拼 [`FormInput`] 交给 [`plan_save`]，之后和表单一样走
//! `HostStore::save_host_plan`。所以密码身份的名字（`<名称> 的密码`）、独占规则、名称长度之类的校验
//! 都和表单保持一致，表单改了这里自动跟着。
//!
//! 不依赖 GPUI：单测直接盯这些规则。

use zeeterm_core::model::{AuthMethod, Host, Identity, Protocol, QuickTarget};

use super::host_form::{
    FormInput, SavePlan, SerialInput, TelnetInput, initial_proxy_mode, plan_save,
};
use super::protocol_form::{FieldError, FormField};
use crate::i18n::Msg;

/// 快速连接「保存到主机库」相关的界面文案。
#[derive(Clone, Copy, Debug)]
pub(super) enum QuickSaveMsg {
    /// 勾选框的标题。
    Save,
    /// 勾选框下面的一行说明。
    SaveHint,
    /// 名称输入框的标签。
    NameLabel,
    NameEmpty,
    /// 勾上保存之后，对话框顶部那行说明代替「直接连 …，不会保存到主机库」。
    NoteSavePrefix,
    NoteSaveSuffix,
    SavedPrefix,
    SavedSuffix,
}

impl Msg for QuickSaveMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::Save => "保存到主机库",
            Self::SaveHint => "勾上后先存成一台新主机，再用它连接；下次可以直接从主机列表连。",
            Self::NameLabel => "名称",
            Self::NameEmpty => "名称不能为空",
            Self::NoteSavePrefix => "保存到主机库并连接 ",
            Self::NoteSaveSuffix => "。",
            Self::SavedPrefix => "已保存主机「",
            Self::SavedSuffix => "」",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::Save => "Save to host library",
            Self::SaveHint => {
                "Saves it as a new host first, then connects with it; next time connect from the host list."
            }
            Self::NameLabel => "Name",
            Self::NameEmpty => "The name cannot be empty",
            Self::NoteSavePrefix => "Save to the host library and connect to ",
            Self::NoteSaveSuffix => ".",
            Self::SavedPrefix => "Saved host “",
            Self::SavedSuffix => "”",
        }
    }

    fn id(&self) -> &'static str {
        match self {
            Self::Save => "Simpan ke pustaka host",
            Self::SaveHint => {
                "Menyimpannya sebagai host baru dulu, lalu terhubung dengannya; lain kali hubungkan dari daftar host."
            }
            Self::NameLabel => "Nama",
            Self::NameEmpty => "Nama tidak boleh kosong",
            Self::NoteSavePrefix => "Simpan ke pustaka host dan hubungkan ke ",
            Self::NoteSaveSuffix => ".",
            Self::SavedPrefix => "Host tersimpan “",
            Self::SavedSuffix => "”",
        }
    }
}

/// 保存名称的默认值：主机地址（IPv6 不带方括号，`QuickTarget::host` 本来就是裸地址）。
pub(super) fn default_save_name(target: &QuickTarget) -> String {
    target.host.clone()
}

/// 勾了「保存到主机库」之后要做的保存：未分组的 SSH 主机，地址 / 端口 / 用户名取自解析结果，
/// 密码认证。`password` 为空就不存密码（连接时照常询问）。
///
/// 名称留空（含只有空白）报 [`FormField::Name`] 的错，由对话框显示、不关对话框。
pub(super) fn plan_quick_save(
    target: &QuickTarget,
    name: &str,
    password: &str,
    identities: &[Identity],
    hosts: &[Host],
) -> Result<SavePlan, FieldError> {
    if name.trim().is_empty() {
        return Err(FieldError::new(
            FormField::Name,
            crate::i18n::t(QuickSaveMsg::NameEmpty),
        ));
    }
    let port = target.port.to_string();
    let input = FormInput {
        name,
        address: &target.host,
        port: &port,
        username: &target.username,
        password,
        group: None,
        auth: AuthMethod::Password,
        identity: None,
        // 和新建主机表单的默认一致：跟随全局默认代理。
        proxy_mode: initial_proxy_mode(None),
        proxy: None,
        jump: None,
        legacy: false,
        protocol: Protocol::Ssh,
        x11: false,
        telnet: TelnetInput::defaults(),
        serial: SerialInput::defaults(),
    };
    plan_save(&input, None, identities, hosts, None)
}

#[cfg(test)]
mod tests {
    use zeeterm_core::model::{ProxyMode, parse_quick_target};

    use super::super::host_form::{IdentityAction, default_password_name};
    use super::*;

    fn target(text: &str) -> QuickTarget {
        parse_quick_target(text).expect("合法")
    }

    #[test]
    fn the_default_name_is_the_address_without_brackets() {
        assert_eq!(
            default_save_name(&target("ops@192.0.2.10:2222")),
            "192.0.2.10"
        );
        assert_eq!(
            default_save_name(&target("ops@[2001:db8::1]:2222")),
            "2001:db8::1"
        );
        assert_eq!(
            default_save_name(&target("ssh ops@[2001:db8::1] -p 2222")),
            "2001:db8::1"
        );
    }

    #[test]
    fn the_draft_is_an_ungrouped_ssh_host_with_password_auth() {
        let plan =
            plan_quick_save(&target("ops@192.0.2.10:2222"), "web-1", "pw", &[], &[]).expect("合法");
        let draft = &plan.draft;
        assert_eq!(draft.id, None);
        assert_eq!(draft.name, "web-1");
        assert_eq!(draft.host, "192.0.2.10");
        assert_eq!(draft.port, 2222);
        assert_eq!(draft.username, "ops");
        assert_eq!(draft.group_id, None);
        assert_eq!(draft.auth_method, AuthMethod::Password);
        assert_eq!(draft.proxy_mode, ProxyMode::Default);
        assert!(draft.proxy_id.is_none() && draft.jump_host_id.is_none());
        assert!(!draft.legacy_algorithms);
        // 普通 SSH：协议设置不带，库里用默认值。
        assert!(draft.protocol.is_none());
        assert!(plan.release.is_none());
    }

    #[test]
    fn ipv6_is_saved_as_a_bare_address() {
        let plan =
            plan_quick_save(&target("ops@[2001:db8::1]:22"), "v6", "", &[], &[]).expect("合法");
        assert_eq!(plan.draft.host, "2001:db8::1");
        assert_eq!(plan.draft.port, 22);
    }

    #[test]
    fn a_blank_name_is_an_error_on_the_name_field() {
        for name in ["", "   "] {
            let err = plan_quick_save(&target("ops@192.0.2.10"), name, "pw", &[], &[])
                .expect_err("名称为空");
            assert_eq!(err.field, FormField::Name);
            assert!(!err.message.is_empty());
        }
    }

    #[test]
    fn an_empty_password_stores_no_password() {
        let plan = plan_quick_save(&target("ops@192.0.2.10"), "web-1", "", &[], &[]).expect("合法");
        assert_eq!(plan.identity, IdentityAction::None);
        assert_eq!(plan.draft.identity_id, None);
    }

    #[test]
    fn a_typed_password_becomes_the_hosts_own_password_named_like_the_form_does() {
        let plan =
            plan_quick_save(&target("ops@192.0.2.10"), "web-1", "pw", &[], &[]).expect("合法");
        match plan.identity {
            IdentityAction::Create { draft } => {
                assert_eq!(draft.name, default_password_name("web-1"));
                assert_eq!(draft.secret, "pw");
            }
            other => panic!("应该新建一条密码：{other:?}"),
        }
    }
}
