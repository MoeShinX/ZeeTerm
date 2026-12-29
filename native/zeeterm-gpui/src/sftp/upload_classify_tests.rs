//! U79 S5.2：拖入 / 菜单上传时，文件属性在后台读，界面线程不碰磁盘；目标目录在松手那一刻定下；
//! 等待期间断线、重连或关了视图就不提交。
//!
//! 真的建出文件视图（主机 7 不存在，不连服务器），把一个内存数据面的引擎塞进去。没设 `ZEETERM_DATA_DIR` 就跳过。
//! 不写 `use super::*`：父模块 glob 进来的 `gpui_kit::test` 会盖掉内置的 `#[test]`。

use std::sync::Arc;

use ::gpui::{TestAppContext, WindowHandle};
use zeeterm_core::sftp::transfer::memory::MemoryEndpoints;
use zeeterm_core::sftp::transfer::{
    ConflictResolver, OverwriteAll, TransferEngine, TransferOptions,
};

use super::SftpDemo;
use super::transfer::UploadSource;
use crate::settings_store::AppSettings;

fn open(cx: &mut TestAppContext) -> Option<WindowHandle<SftpDemo>> {
    if std::env::var_os("ZEETERM_DATA_DIR").is_none() {
        eprintln!("跳过后台分类上传的窗口测试：需要 ZEETERM_DATA_DIR 指向独立数据目录");
        return None;
    }
    cx.update(|cx| {
        gpui_kit::init(cx);
        AppSettings::init_for_test(cx);
    });
    let window = cx.add_window(|window, cx| SftpDemo::new_embedded(window, cx, 7, None, true));
    window
        .update(cx, |view, _, _| {
            let resolver: Arc<dyn ConflictResolver> = Arc::new(OverwriteAll);
            let (engine, _events) = TransferEngine::new(
                Arc::new(MemoryEndpoints::new("/remote")),
                resolver,
                TransferOptions::default(),
            );
            view.engine = Some(engine);
            view.phase = super::Phase::Ready;
            view.remote.path = "/remote".to_owned();
        })
        .expect("view");
    Some(window)
}

fn scratch(tag: &str) -> (std::path::PathBuf, Vec<std::path::PathBuf>) {
    let root = std::env::temp_dir().join(format!("zeeterm-u79-s5-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("folder")).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("folder").join("b.txt"), b"b").unwrap();
    let paths = vec![
        root.join("a.txt"),
        root.join("folder"),
        root.join("missing.txt"),
    ];
    (root, paths)
}

/// 松手时不在界面线程读属性：调用返回时还没有任务行；后台分类完再按原顺序、同一批次提交到松手时的目录。
#[gpui::test]
fn dropped_paths_are_classified_off_the_ui_thread_and_keep_order_and_target(
    cx: &mut TestAppContext,
) {
    let Some(window) = open(cx) else {
        return;
    };
    let (root, paths) = scratch("order");
    window
        .update(cx, |view, _, cx| {
            view.upload_local_paths(&paths, "/remote/at-drop", UploadSource::Drop, cx);
            assert!(
                view.transfers.is_empty(),
                "分类要放到后台做，松手那一刻不该已经提交"
            );
            // 用户接着切到别的目录：不影响这一批的目标。
            view.remote.path = "/remote/elsewhere".to_owned();
        })
        .expect("view");
    cx.run_until_parked();
    window
        .update(cx, |view, _, _| {
            let names: Vec<&str> = view.transfers.iter().map(|row| row.name.as_str()).collect();
            assert_eq!(names, vec!["a.txt", "folder"], "顺序不变");
            assert_eq!(view.transfers[0].target, "/remote/at-drop/a.txt");
            assert_eq!(view.transfers[1].target, "/remote/at-drop/folder");
            assert_eq!(view.transfers[0].batch, view.transfers[1].batch, "同一批次");
            assert!(view.transfers[0].batch.is_some());
            assert!(
                view.status_is_error,
                "不存在的那一项要报出来：{}",
                view.status
            );
            assert!(view.status.contains("missing.txt"), "{}", view.status);
        })
        .expect("view");
    let _ = std::fs::remove_dir_all(&root);
}

/// 分类期间断线（引擎没了 / 换了新引擎）：不提交，给出提示。
#[gpui::test]
fn a_disconnect_while_classifying_drops_the_batch_with_a_notice(cx: &mut TestAppContext) {
    let Some(window) = open(cx) else {
        return;
    };
    let (root, paths) = scratch("disconnect");
    window
        .update(cx, |view, _, cx| {
            view.upload_local_paths(&paths, "/remote", UploadSource::Drop, cx);
            // 等待期间断线：引擎停掉，代号变了。
            view.engine = None;
            view.engine_gen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            view.phase = super::Phase::Disconnected;
        })
        .expect("view");
    cx.run_until_parked();
    window
        .update(cx, |view, _, _| {
            assert!(view.transfers.is_empty(), "断线后不能提交");
            assert!(view.status_is_error, "{}", view.status);
            assert!(
                view.status.contains("断开") || view.status.contains("not uploaded"),
                "要说明这一批没有上传：{}",
                view.status
            );
        })
        .expect("view");
    let _ = std::fs::remove_dir_all(&root);
}
