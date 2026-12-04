//! V2-U67：快速连接对话框的「保存到主机库」窗口测试：不勾选 = 和以前一样只开临时标签、库不动；
//! 勾选 = 存一台新主机（含它独占的密码）再按普通主机连；名称留空对话框不关、有提示。
//!
//! 每一步都真的画一遍窗口（`draw`）：勾选框、名称输入框这类控件的渲染断言（比如 gpui-component 的
//! 「hover style already set」）只在调试版画出来时才会触发，只调逻辑函数看不到。
//!
//! 要一个独立的数据目录（`MainWindow::new` 会打开主机库）：没设 `ZEETERM_DATA_DIR` 就跳过并打印原因。
//! 主机库换成私有的内存库，不往数据目录里写东西。连接地址用本机回环的闲置端口，不会连到任何真实机器。

use ::gpui::{AppContext as _, Focusable as _, TestAppContext, WindowHandle};

use super::MainWindow;
use super::modal::Modal;
use crate::settings_store::AppSettings;

fn open(cx: &mut TestAppContext) -> Option<WindowHandle<MainWindow>> {
    if std::env::var_os("ZEETERM_DATA_DIR").is_none() {
        eprintln!("跳过快速连接保存的窗口测试：需要 ZEETERM_DATA_DIR 指向独立数据目录");
        return None;
    }
    cx.update(|cx| {
        gpui_kit::init(cx);
        AppSettings::init_for_test(cx);
    });
    let window = cx.add_window(MainWindow::new);
    window
        .update(cx, |main, _, _| {
            main.store = super::host_store::HostStore::in_memory()
        })
        .expect("换库");
    Some(window)
}

fn draw(cx: &mut TestAppContext, window: WindowHandle<MainWindow>) {
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .expect("draw");
}

/// 打开快速连接的密码对话框（`target` 是规范写法），并填好密码。
fn open_dialog(
    cx: &mut TestAppContext,
    window: WindowHandle<MainWindow>,
    target: &str,
    password: &str,
) {
    window
        .update(cx, |main, window, cx| {
            main.open_quick_dialog(target.to_owned(), window, cx);
            let Some(Modal::Quick(dialog)) = &main.modal else {
                panic!("应该打开了快速连接对话框");
            };
            dialog
                .password
                .update(cx, |state, cx| state.set_value(password, window, cx));
        })
        .expect("open");
    draw(cx, window);
}

fn set_save(cx: &mut TestAppContext, window: WindowHandle<MainWindow>, save: bool) {
    window
        .update(cx, |main, _, cx| main.quick_save_toggle(save, cx))
        .expect("toggle");
    draw(cx, window);
}

fn set_name(cx: &mut TestAppContext, window: WindowHandle<MainWindow>, name: &str) {
    window
        .update(cx, |main, window, cx| {
            let Some(Modal::Quick(dialog)) = &main.modal else {
                panic!("对话框应该开着");
            };
            dialog
                .name
                .update(cx, |state, cx| state.set_value(name, window, cx));
        })
        .expect("name");
}

/// 点「连接」（Enter 走的同一个入口）。
fn confirm(cx: &mut TestAppContext, window: WindowHandle<MainWindow>) {
    window
        .update(cx, |main, window, cx| main.confirm_modal(window, cx))
        .expect("confirm");
    draw(cx, window);
}

struct Snapshot {
    hosts: usize,
    identities: usize,
    tabs: usize,
    dialog_open: bool,
    error: Option<String>,
    name_in_box: Option<String>,
}

fn snapshot(cx: &mut TestAppContext, window: WindowHandle<MainWindow>) -> Snapshot {
    window
        .update(cx, |main, _, cx| {
            let (dialog_open, error, name_in_box) = match &main.modal {
                Some(Modal::Quick(dialog)) => (
                    true,
                    dialog.error.clone(),
                    Some(dialog.name.read(cx).value().to_string()),
                ),
                _ => (false, None, None),
            };
            Snapshot {
                hosts: main.store.hosts().len(),
                identities: main.store.identities().len(),
                tabs: main.workspace.read(cx).tab_count(),
                dialog_open,
                error,
                name_in_box,
            }
        })
        .expect("snapshot")
}

#[gpui::test]
fn without_the_checkbox_connecting_opens_a_temporary_tab_and_leaves_the_library_alone(
    cx: &mut TestAppContext,
) {
    let Some(window) = open(cx) else {
        return;
    };
    let before = snapshot(cx, window);
    open_dialog(cx, window, "ops@127.0.0.1:1", "pw");
    assert!(snapshot(cx, window).dialog_open);
    confirm(cx, window);
    let after = snapshot(cx, window);
    assert!(!after.dialog_open, "连接后对话框关闭");
    assert_eq!(after.hosts, before.hosts, "不勾保存：主机库数量不变");
    assert_eq!(after.identities, before.identities, "也不存密码");
    assert_eq!(after.tabs, before.tabs + 1, "开了一个临时标签");
    window
        .update(cx, |main, _, cx| {
            let ws = main.workspace.read(cx);
            let last = ws.tab_count() - 1;
            assert_eq!(ws.tab_host_id(last), None, "临时标签不对应主机");
            assert_eq!(
                ws.tab_quick_target(last).as_deref(),
                Some("ops@127.0.0.1:1")
            );
        })
        .expect("tab");
}

#[gpui::test]
fn ticking_save_stores_the_host_with_its_own_password_and_connects_as_a_normal_host(
    cx: &mut TestAppContext,
) {
    let Some(window) = open(cx) else {
        return;
    };
    let before = snapshot(cx, window);
    open_dialog(cx, window, "ops@127.0.0.1:2222", "pw");
    set_save(cx, window, true);
    // 名称默认是主机地址。
    assert_eq!(
        snapshot(cx, window).name_in_box.as_deref(),
        Some("127.0.0.1")
    );
    set_name(cx, window, "web-1");
    confirm(cx, window);

    let after = snapshot(cx, window);
    assert!(!after.dialog_open, "保存成功后对话框关闭");
    assert_eq!(after.hosts, before.hosts + 1, "库里多了一台主机");
    assert_eq!(
        after.identities,
        before.identities + 1,
        "还有它独占的一条密码"
    );
    assert_eq!(after.tabs, before.tabs + 1);
    window
        .update(cx, |main, _, cx| {
            let host = main
                .store
                .hosts()
                .iter()
                .find(|host| host.name == "web-1")
                .expect("新主机在库里")
                .clone();
            assert_eq!(
                (host.host.as_str(), host.port, host.username.as_str()),
                ("127.0.0.1", 2222, "ops")
            );
            assert_eq!(host.group_id, None, "未分组");
            let identity = main
                .store
                .identities()
                .iter()
                .find(|item| Some(item.id) == host.identity_id)
                .expect("主机关联了一条密码");
            assert_eq!(identity.name, "web-1 的密码");
            assert!(identity.has_secret);
            assert_eq!(
                main.tree.selected_host,
                Some(host.id),
                "和表单保存后一样选中它"
            );
            assert!(
                main.test_notices.iter().any(|text| text.contains("web-1")),
                "保存成功的提示里有主机名：{:?}",
                main.test_notices
            );
            let ws = main.workspace.read(cx);
            let last = ws.tab_count() - 1;
            assert_eq!(ws.tab_host_id(last), Some(host.id), "连的是普通主机标签");
            assert_eq!(ws.tab_quick_target(last), None, "不是临时标签");
        })
        .expect("host");
}

#[gpui::test]
fn saving_without_a_password_stores_no_password_and_ipv6_names_have_no_brackets(
    cx: &mut TestAppContext,
) {
    let Some(window) = open(cx) else {
        return;
    };
    open_dialog(cx, window, "ops@[::1]:22", "");
    set_save(cx, window, true);
    assert_eq!(snapshot(cx, window).name_in_box.as_deref(), Some("::1"));
    confirm(cx, window);
    let after = snapshot(cx, window);
    assert!(!after.dialog_open);
    assert_eq!(
        (after.hosts, after.identities),
        (1, 0),
        "没填密码就不存密码"
    );
    window
        .update(cx, |main, _, _| {
            let host = &main.store.hosts()[0];
            assert_eq!((host.name.as_str(), host.host.as_str()), ("::1", "::1"));
            assert_eq!(host.identity_id, None);
        })
        .expect("host");
}

#[gpui::test]
fn a_blank_name_keeps_the_dialog_open_with_a_message_and_keeps_what_was_typed(
    cx: &mut TestAppContext,
) {
    let Some(window) = open(cx) else {
        return;
    };
    let before = snapshot(cx, window);
    open_dialog(cx, window, "ops@127.0.0.1:2222", "pw");
    set_save(cx, window, true);
    set_name(cx, window, "   ");
    confirm(cx, window);

    let after = snapshot(cx, window);
    assert!(after.dialog_open, "名称为空：对话框不关");
    assert!(after.error.is_some(), "对话框里有提示");
    assert_eq!(after.hosts, before.hosts, "不保存");
    assert_eq!(after.tabs, before.tabs, "不连接");
    window
        .update(cx, |main, _, cx| {
            let Some(Modal::Quick(dialog)) = &main.modal else {
                panic!("对话框应该还开着");
            };
            assert_eq!(dialog.password.read(cx).value().as_ref(), "pw", "密码没丢");
            assert_eq!(
                dialog.name.read(cx).value().as_ref(),
                "   ",
                "输入的名称没丢"
            );
        })
        .expect("kept");

    // 改好名称再点连接就能存了；之前的提示随之消失。
    set_name(cx, window, "web-1");
    confirm(cx, window);
    let done = snapshot(cx, window);
    assert!(!done.dialog_open);
    assert_eq!(done.hosts, before.hosts + 1);
}

#[gpui::test]
fn a_host_with_the_same_name_is_not_refused_just_like_the_host_form(cx: &mut TestAppContext) {
    let Some(window) = open(cx) else {
        return;
    };
    for _ in 0..2 {
        open_dialog(cx, window, "ops@127.0.0.1:2222", "pw");
        set_save(cx, window, true);
        set_name(cx, window, "dup");
        confirm(cx, window);
    }
    let after = snapshot(cx, window);
    assert_eq!(after.hosts, 2, "和正式表单一样：重名不拦");
    assert_eq!(after.identities, 2, "各自有一条独占的密码");
}

#[gpui::test]
fn unticking_after_ticking_goes_back_to_a_plain_quick_connect(cx: &mut TestAppContext) {
    let Some(window) = open(cx) else {
        return;
    };
    open_dialog(cx, window, "ops@127.0.0.1:1", "pw");
    set_save(cx, window, true);
    set_name(cx, window, "");
    set_save(cx, window, false);
    confirm(cx, window);
    let after = snapshot(cx, window);
    assert!(!after.dialog_open, "取消勾选后名称为空也不影响连接");
    assert_eq!(after.hosts, 0);
}

#[gpui::test]
fn the_host_page_search_box_recognises_a_pasted_ssh_command(cx: &mut TestAppContext) {
    let Some(window) = open(cx) else {
        return;
    };
    window
        .update(cx, |main, window, cx| {
            let query = main.vault_query.clone();
            query.update(cx, |input, cx| {
                input.set_value("ssh ops@192.0.2.10 -p 22022", window, cx)
            });
            main.search_enter(window, cx);
            let Some(Modal::Quick(dialog)) = &main.modal else {
                panic!("回车应该打开快速连接的密码对话框");
            };
            assert_eq!(dialog.target, "ops@192.0.2.10:22022", "传下去的是规范写法");
            assert_eq!(dialog.name.read(cx).value().as_ref(), "192.0.2.10");
            assert!(!dialog.save, "默认不勾保存");
        })
        .expect("search");
    draw(cx, window);
}

#[gpui::test]
fn tab_walks_password_then_checkbox_then_name_and_space_ticks_the_checkbox(
    cx: &mut TestAppContext,
) {
    let Some(window) = open(cx) else {
        return;
    };
    open_dialog(cx, window, "ops@127.0.0.1:1", "");
    let mut vcx = ::gpui::VisualTestContext::from_window(window.into(), cx);
    let focus_of = |vcx: &mut ::gpui::VisualTestContext| {
        window
            .update(&mut vcx.cx.clone(), |main, window, cx| {
                let Some(Modal::Quick(dialog)) = &main.modal else {
                    return "closed";
                };
                if dialog.password.read(cx).focus_handle(cx).is_focused(window) {
                    "password"
                } else if dialog.name.read(cx).focus_handle(cx).is_focused(window) {
                    "name"
                } else {
                    "other"
                }
            })
            .expect("focus")
    };
    assert_eq!(focus_of(&mut vcx), "password", "打开时焦点在密码框");
    // 名称框勾上之前不存在，Tab 先停在勾选框上，空格勾上它。
    vcx.update(|window, cx| window.focus_next(cx));
    assert_eq!(focus_of(&mut vcx), "other", "Tab 先到勾选框");
    let space = ::gpui::Keystroke::parse("space").expect("按键");
    vcx.simulate_event(::gpui::KeyDownEvent {
        keystroke: space.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    vcx.simulate_event(::gpui::KeyUpEvent { keystroke: space });
    assert!(is_ticked(&mut vcx, window), "空格勾上了「保存到主机库」");
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    vcx.update(|window, cx| window.focus_next(cx));
    assert_eq!(focus_of(&mut vcx), "name", "再 Tab 到名称框");
}

fn is_ticked(vcx: &mut ::gpui::VisualTestContext, window: WindowHandle<MainWindow>) -> bool {
    window
        .update(
            &mut vcx.cx.clone(),
            |main, _, _| matches!(&main.modal, Some(Modal::Quick(dialog)) if dialog.save),
        )
        .expect("ticked")
}
