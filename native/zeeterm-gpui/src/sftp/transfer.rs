//! 传输：引擎的建立、上传 / 下载任务的提交（一次用户动作一个批次）、进度行、同名文件提问的回答、
//! 暂停 / 继续 / 取消 / 重试、拖放上传、环境变量给的自动化钩子。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ::gpui::{ExternalPaths, Window};
use gpui_kit::*;
use zeeterm_core::sftp::local::download_target;
use zeeterm_core::sftp::path::file_name;
use zeeterm_core::sftp::transfer::backend::{
    SftpChannelProvider, SftpEndpoints, TransferChannelProvider,
};
use zeeterm_core::sftp::transfer::{
    ConflictAction, ConflictBatch, ConflictResolver, Direction, ProgressReport, TransferEngine,
    TransferId, TransferJob, TransferState,
};

use super::engine::{
    ConflictPrompt, DropKind, UiConflictResolver, can_pause, classify_dropped_path,
    conflict_action_label, conflict_decision, direction_label, local_file_name,
    resolve_remote_child, same_scope, upload_dir_target, upload_target,
};
use super::menu::MenuAction;
use super::paste::PeerRef;
use super::{Phase, RemoteOp, SftpDemo, SftpMsg, TestHook, TransferRow};
use crate::error_text::error_text;
use crate::i18n::t;
use crate::ssh_backend::runtime;

/// 下载 / 本地复制完成后要交给系统文件管理器打开的路径：
/// 目标本身还在就直接指向它（在资源管理器 / Finder 里直接选中该文件）；若因重命名/移动已不在，退回其父目录。
pub(super) fn reveal_local_path(target: &str) -> Option<PathBuf> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.exists() {
        return Some(path);
    }
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty() && parent.exists())
        .map(Path::to_path_buf)
        .or(Some(path))
}

/// 按任务号找传输行。任务号在整个进程内唯一（见 `TransferEngine` 的发号），所以断线重建引擎后
/// 旧引擎留下的行不会和新任务撞号；这里只管按号找，不需要再区分是哪个引擎的。
pub(super) fn find_row(rows: &mut [TransferRow], id: TransferId) -> Option<&mut TransferRow> {
    rows.iter_mut().find(|row| row.id == id)
}

/// 清除历史组（核对一致的已完成、已取消、已跳过）：失败与核对不一致的行留着；
/// 同步调 `engine.forget` 清引擎记录，仍在跑的任务号（例如刚点了重试）留着。
/// 清掉的行对应的详情展开状态一并清理。返回实际清掉的行数。
pub(super) fn clear_history_rows(
    transfers: &mut Vec<TransferRow>,
    expanded: &mut HashSet<TransferId>,
    engine: Option<&TransferEngine>,
) -> usize {
    let history_ids: Vec<TransferId> = transfers
        .iter()
        .filter(|row| super::queue::is_history_row(&row.facts()))
        .map(|row| row.id)
        .collect();
    if history_ids.is_empty() {
        return 0;
    }
    let non_direct_ids: Vec<TransferId> = transfers
        .iter()
        .filter(|row| !row.is_direct() && super::queue::is_history_row(&row.facts()))
        .map(|row| row.id)
        .collect();
    let kept: HashSet<TransferId> = engine
        .filter(|_| !non_direct_ids.is_empty())
        .map(|engine| engine.forget(&non_direct_ids).into_iter().collect())
        .unwrap_or_default();
    let removable: HashSet<TransferId> = history_ids
        .into_iter()
        .filter(|id| !kept.contains(id))
        .collect();
    if removable.is_empty() {
        return 0;
    }
    let before = transfers.len();
    transfers.retain(|row| !removable.contains(&row.id));
    for id in &removable {
        expanded.remove(id);
    }
    before - transfers.len()
}

/// 移除单条终态记录（不删文件）。还在跑的任务（含引擎里未结束的）不会移除。
pub(super) fn remove_single_row(
    transfers: &mut Vec<TransferRow>,
    expanded: &mut HashSet<TransferId>,
    engine: Option<&TransferEngine>,
    id: TransferId,
) -> bool {
    let Some(pos) = transfers
        .iter()
        .position(|row| row.id == id && row.state.is_terminal())
    else {
        return false;
    };
    if let Some(engine) = engine
        && !engine.forget(&[id]).is_empty()
    {
        return false;
    }
    transfers.remove(pos);
    expanded.remove(&id);
    true
}

/// 失败的行重新提交所需的东西（纯数据，方便单测）。
pub(super) struct ResubmitPlan {
    pub(super) job: TransferJob,
    /// 跨主机复制：要登记进新引擎的 (登记名, 源主机数据面)；同一台主机上的任务是 `None`。
    pub(super) peer_provider: Option<(String, Arc<dyn TransferChannelProvider>)>,
    /// 重新提交后新行要记下来的 `PeerRef`（源重连换了新数据面时指向新数据面）。
    pub(super) refreshed_peer: Option<super::paste::PeerRef>,
}

/// 重试跨主机复制前，找出源主机现在该用的数据面，返回它和更新过的 [`PeerRef`]。
///
/// 源视图还开着就只认它的槽位：旧数据面的弱引用不能当「还能用」的依据，目标引擎的登记表一直
/// 强引用着它，源断线以后照样升得上去，拿它重试只会一直报连接已断。
/// - 源没连上、`server_key` 变了 → 拒绝；
/// - 源视图已关 → 旧数据面还有人持有就接着用，没有就拒绝。
///
/// 任何一种都不退回成 `peer: None`，那会从目标主机上读文件。
fn resolve_peer(
    peer: &super::paste::PeerRef,
) -> Result<(Arc<dyn TransferChannelProvider>, super::paste::PeerRef), String> {
    let provider = match peer.source_slot.as_ref().and_then(|slot| slot.upgrade()) {
        Some(slot) => {
            let guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(live) = guard.as_ref() else {
                return Err(t(SftpMsg::PasteSourceNotConnected).to_owned());
            };
            if live.server_key != peer.server_key {
                return Err(t(SftpMsg::PasteSourceChanged).to_owned());
            }
            Arc::clone(&live.provider)
        }
        None => peer
            .provider
            .upgrade()
            .ok_or_else(|| t(SftpMsg::PasteSourceClosed).to_owned())?,
    };
    let mut updated = peer.clone();
    updated.provider = Arc::downgrade(&provider);
    Ok((provider, updated))
}

/// 由一个失败的行重建任务。行记着跨主机复制的源端就带上它（`peer` 用同一个登记名），
/// 源的数据面按 [`resolve_peer`] 的规则取。
pub(super) fn plan_resubmit(row: &TransferRow) -> Result<ResubmitPlan, String> {
    let (peer_provider, refreshed_peer) = match &row.peer {
        None => (None, None),
        Some(peer) => {
            let (provider, updated) = resolve_peer(peer)?;
            (Some((peer.name.clone(), provider)), Some(updated))
        }
    };
    Ok(ResubmitPlan {
        job: TransferJob {
            direction: row.direction,
            source: row.source.clone(),
            target: row.target.clone(),
            recursive: true,
            peer: row.peer.as_ref().map(|peer| peer.name.clone()),
        },
        peer_provider,
        refreshed_peer,
    })
}

/// 一次本地路径批量上传的来源：拖放与右键菜单共用同一套提交，仅状态栏与缺路径文案不同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadSource {
    Drop,
    Menu,
}

/// 一次本地路径批量上传（拖放或右键「上传」菜单）的提交结果。
pub(super) struct BatchUploadOutcome {
    pub(super) started: Vec<TransferRow>,
    pub(super) first_error: Option<String>,
    #[cfg(test)]
    pub(super) batch_id: u64,
}

/// 一个上传任务：文件（`recursive = false`）或整个目录，落在 `remote_dir` 下、沿用本地名字。
/// 所有上传入口（菜单、拖放、本地栏「上传到远端」、脚本）都从这里造任务，规则只有一份。
fn upload_job(local: &str, remote_dir: &str, recursive: bool) -> Result<TransferJob, String> {
    if remote_dir.is_empty() {
        return Err(t(SftpMsg::RemoteDirNotReady).to_owned());
    }
    let target = if recursive {
        upload_dir_target(remote_dir, local)?
    } else {
        upload_target(remote_dir, local)?
    };
    Ok(TransferJob {
        direction: Direction::Upload,
        source: local.to_owned(),
        target,
        recursive,
        peer: None,
    })
}

/// 把任务交给引擎并造出它在队列里的那一行。`submit` 内部 `tokio::spawn`，所以要套 runtime 上下文；
/// 带 `batch` 时任务属于那个批次（「全部覆盖 / 跳过」只在批次内生效）。
fn submit_row(
    engine: &TransferEngine,
    runtime: &tokio::runtime::Runtime,
    job: TransferJob,
    name: String,
    batch: Option<&Arc<ConflictBatch>>,
) -> TransferRow {
    let direction = job.direction;
    let (source, target) = (job.source.clone(), job.target.clone());
    let id = {
        let _guard = runtime.enter();
        match batch {
            Some(batch) => engine.submit_in_batch(job, batch),
            None => engine.submit(job),
        }
    };
    TransferRow::new(
        id,
        name,
        direction,
        batch.map(|batch| batch.id()),
        source,
        target,
    )
}

/// 一组本地路径逐个分类（文件 / 目录 / 不存在），顺序不变。要读文件属性（网络盘断开时会卡住），
/// 只在后台调用（U79 S5）。
pub(super) fn classify_local_paths(paths: &[PathBuf]) -> Vec<(PathBuf, DropKind)> {
    paths
        .iter()
        .map(|path| (path.clone(), classify_dropped_path(path)))
        .collect()
}

/// 遍历一组本地路径 → 按文件 / 目录分类 → 排进同一个批次 → 汇总已排任务与第一条错误。
/// 拖放和远端右键「上传」菜单共用这一份逻辑（测试用；界面上分类在后台做，见 `upload_local_paths`）。
#[cfg(test)]
pub(super) fn submit_local_uploads(
    engine: &TransferEngine,
    runtime: &tokio::runtime::Runtime,
    paths: &[PathBuf],
    remote_dir: &str,
    missing_prefix: SftpMsg,
) -> BatchUploadOutcome {
    submit_classified_uploads(
        engine,
        runtime,
        &classify_local_paths(paths),
        remote_dir,
        missing_prefix,
    )
}

/// 把已经分好类的本地路径按原顺序排进同一个批次，汇总已排任务与第一条错误（不碰磁盘）。
pub(super) fn submit_classified_uploads(
    engine: &TransferEngine,
    runtime: &tokio::runtime::Runtime,
    classified: &[(PathBuf, DropKind)],
    remote_dir: &str,
    missing_prefix: SftpMsg,
) -> BatchUploadOutcome {
    let batch = engine.new_batch();
    #[cfg(test)]
    let batch_id = batch.id();
    let mut started = Vec::new();
    let mut first_error = None;
    for (path, kind) in classified {
        let local = path.display().to_string();
        let job = match kind {
            DropKind::File => upload_job(&local, remote_dir, false),
            DropKind::Dir => upload_job(&local, remote_dir, true),
            DropKind::Missing => Err(format!("{}{local}", t(missing_prefix))),
        };
        match job {
            Ok(job) => started.push(submit_row(
                engine,
                runtime,
                job,
                local_file_name(&local),
                Some(&batch),
            )),
            Err(err) => {
                first_error.get_or_insert(err);
            }
        }
    }
    BatchUploadOutcome {
        started,
        first_error,
        #[cfg(test)]
        batch_id,
    }
}

impl SftpDemo {
    // ---- 远端编辑器 ----

    /// 打开远端编辑器（菜单、双击和自动化钩子共用这一条）。目录不能用文件句柄读写，直接说清楚。
    pub(super) fn start_edit(
        &mut self,
        path: String,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let channel = self.connected_channel()?;
        if let Some(entry) = self.remote.raw.iter().find(|entry| entry.path == path) {
            if entry.is_enterable() {
                return Err(format!(
                    "{}{}",
                    entry.name,
                    t(SftpMsg::TransferDirCannotEditSuffix)
                ));
            }
            // 有损解码出来的名字不能拿去操作：服务器上的原名不是这个。
            if !entry.name_is_utf8 {
                return Err(format!(
                    "{}{}",
                    entry.name,
                    t(SftpMsg::TransferNotUtf8CannotEditSuffix)
                ));
            }
        }
        self.say(format!(
            "{}{}",
            t(SftpMsg::TransferOpeningPrefix),
            file_name(&path)
        ));
        // 正式界面：主窗口里开一个编辑器标签（同一个文件不重复开）；没有主窗口（调试用的独立 SFTP 窗口）
        // 才退回独立的编辑窗口。
        let spec = crate::remote_editor::OpenSpec {
            host_id: self.host_id,
            host_label: self.host_label.clone(),
            path: path.clone(),
            source: crate::remote_editor::ChannelSource::Ready(channel.clone()),
        };
        if !crate::main_window::editor_tabs::open_in_main_window(cx, spec) {
            crate::remote_editor::open_remote_editor_window(
                cx,
                channel,
                self.host_id,
                path,
                self.host_label.clone(),
            );
        }
        Ok(())
    }

    // ---- 引擎 ----

    /// 建立传输引擎：它向 provider 另开一条 SFTP 通道，浏览用的那条不受影响。
    pub(super) fn start_engine(&mut self) {
        let Some(factory) = self.factory.clone() else {
            return;
        };
        let provider = Arc::new(SftpChannelProvider::new(factory.connection(), None));
        let endpoints = Arc::new(SftpEndpoints::new(provider.clone()));
        // 同名文件由这个窗口回答；自动化钩子有值时它直接答，不弹面板。
        let resolver = Arc::new(UiConflictResolver::new(
            self.sender.clone(),
            self.conflict_automation,
        ));
        let decision_maker: Arc<dyn ConflictResolver> = resolver.clone();
        let (engine, mut events) = TransferEngine::new(
            endpoints.clone(),
            decision_maker,
            // 设置页「SFTP」里的同时传输数、保留修改时间 / 权限（打开这个 SFTP 标签时读一次）。
            crate::app_prefs::AppPrefs::load_default_db().transfer_options(),
        );
        match runtime() {
            Ok(runtime) => {
                let sender = self.sender.clone();
                // 新引擎的代号：旧引擎的转发任务看到代号变了就退出（断线后重建引擎时，旧任务号的事件
                // 不能落到新引擎的行上）。
                let generation = self.engine_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let current = Arc::clone(&self.engine_gen);
                runtime.spawn(async move {
                    while let Some(event) = events.recv().await {
                        if current.load(Ordering::SeqCst) != generation {
                            break;
                        }
                        // 窗口关掉之后接收端已经没了，转发任务自己退出。
                        let event = super::SftpEvent::Transfer { generation, event };
                        if sender.send(event).is_err() {
                            break;
                        }
                    }
                });
                self.resolver = Some(resolver);
                if let Some(server_key) = self.channel.as_ref().map(|c| c.server_key().to_owned()) {
                    let dyn_provider: Arc<dyn TransferChannelProvider> = provider.clone();
                    *self
                        .live_peer
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                        Some(super::paste::LivePeer {
                            server_key,
                            provider: dyn_provider,
                        });
                }
                self.provider = Some(provider);
                self.engine = Some(engine);
                self.endpoints = Some(endpoints);
            }
            Err(err) => self.warn(err),
        }
    }

    // ---- 自动化钩子 ----

    /// 环境变量给的自动化动作：连上并且首条目录读回来之后各跑一次。
    /// 传输立刻排进引擎；远端写操作排进队列按顺序跑。
    pub(super) fn run_hooks(&mut self, cx: &mut Context<Self>) {
        let hooks = std::mem::take(&mut self.pending_hooks);
        for hook in hooks {
            let result = match hook {
                // 钩子也落在本地栏的初始目录里，和手动下载同一个落点。
                TestHook::Download(remote) => {
                    let dir = Path::new(&self.local.path).to_path_buf();
                    self.in_new_batch(|this| this.start_download_to(&dir, &remote))
                }
                TestHook::DownloadDir(remote) => {
                    let dir = Path::new(&self.local.path).to_path_buf();
                    self.in_new_batch(|this| this.start_dir_download_to(&dir, &remote))
                }
                TestHook::Upload(local) => self.in_new_batch(|this| this.start_upload(&local)),
                TestHook::UploadDir(local) => {
                    self.in_new_batch(|this| this.start_dir_upload(&local))
                }
                TestHook::Mkdir(name) => {
                    self.pending_ops.push_back(RemoteOp::Mkdir(name));
                    Ok(())
                }
                TestHook::Rename { old, new } => {
                    self.pending_ops.push_back(RemoteOp::Rename { old, new });
                    Ok(())
                }
                TestHook::Delete(name) => {
                    self.pending_ops.push_back(RemoteOp::Delete(name));
                    Ok(())
                }
                TestHook::Chmod { name, mode } => {
                    self.pending_ops.push_back(RemoteOp::Chmod { name, mode });
                    Ok(())
                }
                TestHook::Drop(path) => {
                    let mut paths = ExternalPaths::default();
                    paths.0.push(std::path::PathBuf::from(path));
                    self.handle_drop(&paths, None, cx);
                    Ok(())
                }
                // 打开编辑器不动远端列表，和其他钩子一样只做一次。
                TestHook::Edit(name) => resolve_remote_child(&self.remote.path, &name)
                    .and_then(|path| self.start_edit(path, cx)),
                TestHook::Invalid(message) => Err(message),
            };
            if let Err(err) = result {
                self.warn(format!("{}{err}", t(SftpMsg::OpsAutoOpNotStartedPrefix)));
            }
        }
        self.run_next_hook_op(cx);
    }

    // ---- 进度 ----

    /// 把未结束的传输数报给安装前检查；已经结束的行不再算。
    pub(super) fn sync_install_state(&self) {
        self.install_transfers.set(
            self.transfers
                .iter()
                .filter(|row| row.is_unfinished_row())
                .count(),
        );
        self.sync_unfinished_atomic();
    }

    /// 进度事件 → 对应的行；结束事件顺手更新状态栏。
    pub(super) fn apply_report(&mut self, report: ProgressReport) {
        let Some(row) = find_row(&mut self.transfers, report.id) else {
            return;
        };
        row.apply(&report);
        let name = row.name.clone();
        let target = row.shown_target().to_owned();
        // 每一份进度都可能让任务进入 / 离开"未结束"，同步给安装前检查。
        self.sync_install_state();
        if !report.state.is_terminal() {
            return;
        }
        // 任务结束了：它在面板里没人回答的提问作废，批次里的任务都结束了就清掉"全部应用"的选择。
        self.drop_conflicts_of(report.id);
        self.forget_finished_batches();
        let label = direction_label(report.direction);
        let (text, failed) = match &report.state {
            TransferState::Done => {
                if matches!(report.direction, Direction::Download | Direction::LocalCopy)
                    && !target.is_empty()
                {
                    (
                        format!("{label}{}{name} → {target}", t(SftpMsg::TransferDoneSuffix)),
                        false,
                    )
                } else {
                    (
                        format!("{label}{}{name}", t(SftpMsg::TransferDoneSuffix)),
                        false,
                    )
                }
            }
            TransferState::Failed(reason) => (
                format!(
                    "{label}{}{name}{}{reason}{}",
                    t(SftpMsg::TransferFailedSuffix),
                    t(SftpMsg::ParenOpen),
                    t(SftpMsg::ParenClose)
                ),
                true,
            ),
            TransferState::Cancelled => (
                format!("{label}{}{name}", t(SftpMsg::TransferCancelledSuffix)),
                false,
            ),
            TransferState::Skipped => (
                format!("{label}{}{name}", t(SftpMsg::TransferSkippedSuffix)),
                false,
            ),
            _ => return,
        };
        if failed {
            self.warn(text);
        } else {
            self.say(text);
        }
        // 传完的目标就在当前显示的目录里：标成待刷新，由 `auto_refresh` 合并后刷新（U79 S2）。
        if matches!(&report.state, TransferState::Done) {
            self.mark_transfer_done(report.direction, &target);
        }
    }

    /// 任务取消 / 结束：它在面板上等回答的提问一并撤掉，引擎那边按跳过收尾。
    pub(super) fn drop_conflicts_of(&mut self, id: TransferId) {
        if let Some(resolver) = &self.resolver {
            resolver.cancel_job(id);
        }
        self.conflicts.retain(|prompt| prompt.info.job != id);
    }

    /// 批次里的任务都结束了：它记住的「全部覆盖 / 跳过」随之作废，下一次提交重新问。
    pub(super) fn forget_finished_batches(&self) {
        let Some(resolver) = &self.resolver else {
            return;
        };
        let active = self.active_batches();
        resolver.retain_batches(&active);
    }

    fn active_batches(&self) -> std::collections::HashSet<u64> {
        self.transfers
            .iter()
            .filter(|row| !row.state.is_terminal())
            .filter_map(|row| row.batch)
            .collect()
    }

    // ---- 提交 ----

    /// 把一组本地路径（文件或目录）排进同一个批次，传到指定的远端目录 `remote_dir`。
    /// 拖放和远端栏右键「上传」菜单共用这一份逻辑；状态栏文案按来源区分。
    pub(super) fn upload_local_paths(
        &mut self,
        paths: &[PathBuf],
        remote_dir: &str,
        source: UploadSource,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            if source == UploadSource::Drop {
                self.warn(t(SftpMsg::TransferDropNone));
                self.queue_open = true;
                cx.notify();
            }
            return;
        }
        let missing_prefix = match source {
            UploadSource::Drop => SftpMsg::TransferDropMissingPrefix,
            UploadSource::Menu => SftpMsg::TransferUploadMissingPrefix,
        };
        if self.engine.is_none() {
            self.report_local_upload(
                source,
                0,
                Some(t(SftpMsg::TransferEngineNotReady).to_owned()),
                cx,
            );
            return;
        }
        // 分类要读文件属性（网络盘断开时会卡住窗口）：放到后台，做完再回界面提交（U79 S5）。
        // 目标目录在这一刻定下，不跟着用户后来切换的目录走；记下引擎代号，等待期间断线 / 重连就不提交。
        let generation = self.engine_gen.load(Ordering::SeqCst);
        let owned = paths.to_vec();
        let remote_dir = remote_dir.to_owned();
        cx.spawn(async move |this, cx| {
            let classified = cx
                .background_executor()
                .spawn(async move { classify_local_paths(&owned) })
                .await;
            // 视图已经关了：`update` 失败，什么也不提交。
            let _ = this.update(cx, |this, cx| {
                this.finish_local_uploads(
                    &classified,
                    &remote_dir,
                    source,
                    missing_prefix,
                    generation,
                    cx,
                );
            });
        })
        .detach();
    }

    /// 后台分类完回到界面：连接还是分类前那一条才提交，否则丢掉这一批并提示。
    fn finish_local_uploads(
        &mut self,
        classified: &[(PathBuf, DropKind)],
        remote_dir: &str,
        source: UploadSource,
        missing_prefix: SftpMsg,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let same_connection =
            self.engine_gen.load(Ordering::SeqCst) == generation && self.phase == Phase::Ready;
        let engine = self.engine.as_ref().map(Arc::clone);
        let (started, first_error) = match (same_connection, engine, runtime()) {
            (true, Some(engine), Ok(rt)) => {
                let outcome =
                    submit_classified_uploads(&engine, rt, classified, remote_dir, missing_prefix);
                let count = outcome.started.len();
                self.transfers.extend(outcome.started);
                self.sync_install_state();
                (count, outcome.first_error)
            }
            (true, Some(_), Err(err)) => (0, Some(err)),
            _ => {
                self.warn(t(SftpMsg::TransferUploadDroppedDisconnected));
                self.queue_open = true;
                cx.notify();
                return;
            }
        };
        self.report_local_upload(source, started, first_error, cx);
    }

    /// 一批本地上传提交完以后的状态栏文案（拖放和菜单不同）。
    fn report_local_upload(
        &mut self,
        source: UploadSource,
        started: usize,
        first_error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match source {
            UploadSource::Menu => self.report_started(started, first_error, Direction::Upload),
            UploadSource::Drop => match (started, first_error) {
                (0, Some(err)) => self.warn(err),
                (0, None) => self.warn(t(SftpMsg::TransferDropNone)),
                (count, None) => {
                    let items = crate::i18n::count(
                        count as u64,
                        t(SftpMsg::ItemCountSuffix),
                        "item",
                        "items",
                    );
                    self.say(format!("{}{items}", t(SftpMsg::TransferDropCountPrefix)))
                }
                (count, Some(err)) => {
                    let items = crate::i18n::count(
                        count as u64,
                        t(SftpMsg::ItemCountSuffix),
                        "item",
                        "items",
                    );
                    self.warn(format!(
                        "{}{items}{}{err}",
                        t(SftpMsg::TransferDropCountPrefix),
                        t(SftpMsg::OpsQueuedSomeSuffix)
                    ))
                }
            },
        }
        self.queue_open = true;
        cx.notify();
    }

    /// 系统文件拖放：拖进来的文件 / 目录都落到远端当前目录。
    ///
    /// 拖动是显式动作；同名文件由引擎逐个提问。一项失败不影响其他项，
    /// 状态栏报开始了几项，失败时带上第一条错误。
    pub(super) fn handle_drop(
        &mut self,
        paths: &ExternalPaths,
        onto_dir: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if onto_dir.is_none() && self.remote.is_switching_dir() {
            self.warn(t(SftpMsg::OpsRemoteDirSwitching));
            cx.notify();
            return;
        }
        // 落在目录行上就传进那个目录，否则是远端栏的当前目录。
        let remote_dir = onto_dir.unwrap_or_else(|| self.remote.path.clone());
        self.upload_local_paths(paths.paths(), &remote_dir, UploadSource::Drop, cx);
    }

    /// 排一个下载任务；本地落点的名字交给 `download_target`（非法字符、越界都挡在那一层）。
    /// 目标已存在时由引擎的同名文件提问来处理。
    pub(super) fn start_download_to(
        &mut self,
        local_dir: &Path,
        remote: &str,
    ) -> Result<(), String> {
        self.download_job(local_dir, remote, false)
    }

    /// 排一个整目录下载：远端目录 → `local_dir/<远端目录名>`，展开和建目录都由引擎做。
    /// 树里面的同名文件由引擎逐个问，界面的同名文件面板回答。
    pub(super) fn start_dir_download_to(
        &mut self,
        local_dir: &Path,
        remote: &str,
    ) -> Result<(), String> {
        self.download_job(local_dir, remote, true)
    }

    fn download_job(
        &mut self,
        local_dir: &Path,
        remote: &str,
        recursive: bool,
    ) -> Result<(), String> {
        let remote = remote.trim();
        if remote.is_empty() {
            return Err(t(SftpMsg::TransferRemotePathEmpty).to_owned());
        }
        std::fs::create_dir_all(local_dir).map_err(|err| {
            format!(
                "{}{}{}{err}{}",
                t(SftpMsg::TransferCreateLocalDirFailedPrefix),
                local_dir.display(),
                t(SftpMsg::ParenOpen),
                t(SftpMsg::ParenClose)
            )
        })?;
        let target = download_target(local_dir, remote).map_err(|err| error_text(&err))?;
        let name = file_name(remote);
        self.submit_job(
            TransferJob {
                direction: Direction::Download,
                source: remote.to_owned(),
                target: target.display().to_string(),
                recursive,
                peer: None,
            },
            name,
        )
    }

    /// 排一个上传任务；远端名字沿用本地文件名，落在当前远端目录里。
    pub(super) fn start_upload(&mut self, local_path: &str) -> Result<(), String> {
        let dir = self.remote.path.clone();
        self.start_upload_to(local_path, &dir)
    }

    /// 同 [`Self::start_upload`]，落在指定的远端目录里（拖到对面栏的目录行上时用）。
    pub(super) fn start_upload_to(
        &mut self,
        local_path: &str,
        remote_dir: &str,
    ) -> Result<(), String> {
        let local = local_path.trim();
        if local.is_empty() {
            return Err(t(SftpMsg::TransferUploadFilePrompt).to_owned());
        }
        let path = Path::new(local);
        if path.is_dir() {
            return Err(format!("{local}{}", t(SftpMsg::TransferIsDirectorySuffix)));
        }
        if !path.is_file() {
            return Err(format!(
                "{}{local}",
                t(SftpMsg::TransferLocalFileMissingPrefix)
            ));
        }
        let job = upload_job(local, remote_dir, false)?;
        self.submit_job(job, local_file_name(local))
    }

    /// 排一个整目录上传：本地目录 → 远端 `cwd/<本地目录名>`，整棵本地树由引擎展开。
    pub(super) fn start_dir_upload(&mut self, local_path: &str) -> Result<(), String> {
        let dir = self.remote.path.clone();
        self.start_dir_upload_to(local_path, &dir)
    }

    /// 同 [`Self::start_dir_upload`]，落在指定的远端目录里。
    pub(super) fn start_dir_upload_to(
        &mut self,
        local_path: &str,
        remote_dir: &str,
    ) -> Result<(), String> {
        let local = local_path.trim();
        if local.is_empty() {
            return Err(t(SftpMsg::TransferUploadDirPrompt).to_owned());
        }
        if !Path::new(local).is_dir() {
            return Err(format!(
                "{}{local}",
                t(SftpMsg::TransferLocalDirMissingPrefix)
            ));
        }
        let job = upload_job(local, remote_dir, true)?;
        self.submit_job(job, local_file_name(local))
    }

    /// 把这一次用户动作（一次上传 / 下载 / 拖放）提交的所有任务排进同一个新批次。
    /// 「全部覆盖 / 全部跳过」只在这个批次里生效；动作结束批次作用域就清掉。
    pub(super) fn in_new_batch<R>(&mut self, run: impl FnOnce(&mut Self) -> R) -> R {
        self.batch_scope = self.engine.as_ref().map(|engine| engine.new_batch());
        let result = run(self);
        self.batch_scope = None;
        result
    }

    /// 提交任务。`submit` 内部 `tokio::spawn`，所以要套一层 runtime 上下文。
    /// 在 [`Self::in_new_batch`] 里调用时任务属于那个批次。
    fn submit_job(&mut self, job: TransferJob, name: String) -> Result<(), String> {
        self.submit_job_from(job, name, None)
    }

    /// 同 [`Self::submit_job`]；`peer_ref` 是跨主机复制的源端，记在新行上供以后重试用。
    fn submit_job_from(
        &mut self,
        job: TransferJob,
        name: String,
        peer_ref: Option<PeerRef>,
    ) -> Result<(), String> {
        let engine = Arc::clone(
            self.engine
                .as_ref()
                .ok_or_else(|| t(SftpMsg::TransferEngineNotReady).to_owned())?,
        );
        let runtime = runtime()?;
        let direction = job.direction;
        let mut row = submit_row(
            &engine,
            runtime,
            job,
            name.clone(),
            self.batch_scope.as_ref(),
        );
        row.peer = peer_ref;
        self.transfers.push(row);
        self.sync_install_state();
        self.say(format!(
            "{}{}{}{name}",
            t(SftpMsg::TransferQueuedPrefix),
            direction_label(direction),
            t(SftpMsg::TransferQueuedMiddle)
        ));
        Ok(())
    }

    // ---- 队列里一行的操作 ----

    fn owns_transfer(&self, id: TransferId) -> bool {
        self.transfers.iter().any(|row| row.id == id)
    }

    pub(super) fn cancel_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if self.owns_direct_job(id)
            || self
                .left_remote_entity()
                .is_some_and(|l| l.read(cx).owns_direct_job(id))
        {
            self.cancel_direct_transfer(id, cx);
            return;
        }
        if !self.owns_transfer(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| child.cancel_transfer(id, cx));
            cx.notify();
            return;
        }
        if self
            .transfers
            .iter()
            .any(|row| row.id == id && row.cancelling)
        {
            return;
        }
        let Some(engine) = &self.engine else {
            return;
        };
        let accepted = engine.cancel(id);
        let text = if accepted {
            if let Some(row) = find_row(&mut self.transfers, id) {
                row.cancelling = true;
            }
            t(SftpMsg::TransferCancelling)
        } else {
            t(SftpMsg::TransferAlreadyFinished)
        };
        self.say(text);
        // 取消请求不立刻改行状态（要等 `ProgressReport`），但这里顺手同步一次，
        // 免得引擎已经收尾、界面还记着这个任务。
        self.sync_install_state();
        // 它如果正停在"等待处理同名文件"上，面板里那条提问没有意义了：撤掉并让引擎收尾。
        self.drop_conflicts_of(id);
        cx.notify();
    }

    /// "暂停"按钮：只改引擎里的控制标志，不阻塞界面；行状态继续跟
    /// `ProgressReport` 走（真正停下要等当前这一批传完）。已点过取消的行不再接受暂停。
    pub(super) fn pause_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if self.owns_direct_job(id)
            || self
                .left_remote_entity()
                .is_some_and(|l| l.read(cx).owns_direct_job(id))
        {
            return;
        }
        if !self.owns_transfer(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| child.pause_transfer(id, cx));
            cx.notify();
            return;
        }
        if self
            .transfers
            .iter()
            .any(|row| row.id == id && row.cancelling)
        {
            return;
        }
        let Some(engine) = &self.engine else {
            return;
        };
        let text = if engine.pause(id) {
            t(SftpMsg::TransferPausing)
        } else {
            t(SftpMsg::TransferAlreadyFinished)
        };
        self.say(text);
        cx.notify();
    }

    /// "继续"按钮：把控制标志改回运行并唤醒等待中的任务。已点过取消的行不再接受继续。
    pub(super) fn resume_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if self.owns_direct_job(id)
            || self
                .left_remote_entity()
                .is_some_and(|l| l.read(cx).owns_direct_job(id))
        {
            return;
        }
        if !self.owns_transfer(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| child.resume_transfer(id, cx));
            cx.notify();
            return;
        }
        if self
            .transfers
            .iter()
            .any(|row| row.id == id && row.cancelling)
        {
            return;
        }
        let Some(engine) = &self.engine else {
            return;
        };
        let text = if engine.resume(id) {
            t(SftpMsg::TransferResuming)
        } else {
            t(SftpMsg::TransferAlreadyFinished)
        };
        self.say(text);
        cx.notify();
    }

    /// "重试"：失败 / 已取消 / 已跳过的任务用同一个任务号重跑（续传对账把着关；跳过的会重新问同名文件）。
    pub(super) fn retry_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if self.owns_direct_job(id)
            || self
                .left_remote_entity()
                .is_some_and(|l| l.read(cx).owns_direct_job(id))
        {
            self.retry_direct_transfer(id, cx);
            return;
        }
        if !self.owns_transfer(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| child.retry_transfer(id, cx));
            cx.notify();
            return;
        }
        // 引擎里登记的还是任务建立时的源数据面：源断线重连过就已经作废，重试前先换成现在的。
        if let Err(message) = self.refresh_row_peer(id) {
            self.warn(message);
            cx.notify();
            return;
        }
        // `retry` 里面会 `tokio::spawn`：和 `submit` 一样要在 runtime 上下文里调。
        let Ok(runtime) = runtime() else {
            self.warn(t(SftpMsg::OpsNoRuntime));
            return;
        };
        let _guard = runtime.enter();
        let retried = self.engine.as_ref().is_some_and(|engine| engine.retry(id));
        // 引擎不认这个任务号（断线时旧引擎已经停了，重连后是新引擎）：失败的行按原来的来源 / 目标重新排一个。
        if retried {
            if let Some(row) = find_row(&mut self.transfers, id) {
                row.cancelling = false;
            }
            self.say(t(SftpMsg::TransferRetrying));
        } else {
            match self.resubmit_failed(id) {
                Ok(true) => self.say(t(SftpMsg::TransferRetrying)),
                Ok(false) => self.say(t(SftpMsg::TransferCannotRetry)),
                // 跨主机复制的源已经关了：明说原因，行原样保留。
                Err(message) => self.warn(message),
            }
        }
        cx.notify();
    }

    /// 跨主机复制的行：把源主机现在的数据面登记进当前引擎，并记回这一行。其余的行什么也不做。
    fn refresh_row_peer(&mut self, id: TransferId) -> Result<(), String> {
        let Some(row) = find_row(&mut self.transfers, id) else {
            return Ok(());
        };
        let Some(peer) = &row.peer else {
            return Ok(());
        };
        let (provider, updated) = resolve_peer(peer)?;
        if let Some(endpoints) = &self.endpoints {
            endpoints.register_peer(&updated.name, provider);
        }
        row.peer = Some(updated);
        Ok(())
    }

    /// 失败的行在当前引擎里已经没有对应的任务（旧引擎在断线时停了）：按它的方向 / 来源 / 目标重新提交，
    /// 旧行换成新行。只处理 `Failed` 的行。
    ///
    /// - `Ok(true)`：已重新排上；`Ok(false)`：不适用（没有引擎、不是失败行、提交没成），行原样保留；
    /// - `Err(原因)`：跨主机复制的源主机已经关闭，**拒绝**重试（行原样保留）——绝不退回成
    ///   「源 = 目标主机」，那样目标机碰巧有同路径时会复制错内容还报成功。
    pub(super) fn resubmit_failed(&mut self, id: TransferId) -> Result<bool, String> {
        if self.engine.is_none() {
            return Ok(false);
        }
        let Some(position) = self
            .transfers
            .iter()
            .position(|row| row.id == id && matches!(row.state, TransferState::Failed(_)))
        else {
            return Ok(false);
        };
        let plan = plan_resubmit(&self.transfers[position])?;
        // 新引擎的 `peers` 是空的：先把源主机的数据面登记进去，任务才找得到它。
        if let Some((name, provider)) = plan.peer_provider {
            let Some(endpoints) = &self.endpoints else {
                return Err(t(SftpMsg::PasteSourceClosed).to_owned());
            };
            endpoints.register_peer(&name, provider);
        }
        let row = self.transfers.remove(position);
        let source_host = row.source_host.clone();
        let target_host = row.target_host.clone();
        if self
            .submit_job_from(plan.job, row.name.clone(), plan.refreshed_peer)
            .is_err()
        {
            self.transfers
                .insert(position.min(self.transfers.len()), row);
            return Ok(false);
        }
        if let Some(new_row) = self.transfers.last_mut() {
            new_row.source_host = source_host;
            new_row.target_host = target_host;
        }
        Ok(true)
    }

    /// 在系统文件管理器中显示下载（或本地复制）落地的目标路径；文件被改名/移走时退回其父目录。
    pub(super) fn reveal_transfer_target(&self, id: TransferId, cx: &mut Context<Self>) {
        if !self.owns_transfer(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| child.reveal_transfer_target(id, cx));
            return;
        }
        let Some(row) = self.transfers.iter().find(|row| row.id == id) else {
            return;
        };
        if !matches!(row.direction, Direction::Download | Direction::LocalCopy) {
            return;
        }
        // 「在不在」要访问磁盘（慢盘 / 断开的网络盘会卡）：放到后台判断，回到界面再打开（U79 S3）。
        let target = row.shown_target().to_owned();
        cx.spawn(async move |_this, cx| {
            let path = cx
                .background_executor()
                .spawn(async move { reveal_local_path(&target) })
                .await;
            if let Some(path) = path {
                cx.update(|cx| cx.reveal_path(&path));
            }
        })
        .detach();
    }

    /// 队列里一行的右键菜单项被点了。
    pub(super) fn run_transfer_menu(
        &mut self,
        action: MenuAction,
        id: TransferId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            MenuAction::TransferOpenFolder => self.reveal_transfer_target(id, cx),
            MenuAction::TransferRetry => self.retry_transfer(id, cx),
            MenuAction::TransferPause => self.pause_transfer(id, cx),
            MenuAction::TransferResume => self.resume_transfer(id, cx),
            MenuAction::TransferCancel => self.cancel_transfer(id, cx),
            MenuAction::TransferRemove => self.remove_transfer(id, cx),
            MenuAction::TransferSwitchToRelay => self.switch_direct_to_relay(id, cx),
            MenuAction::TransferAbandonTracking => self.ask_abandon_direct_tracking(id, window, cx),
            _ => {}
        }
    }

    /// 移除单条终态记录（只清界面和引擎记录，绝不删文件）。还在跑的任务不会移除。
    pub(super) fn remove_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if self.owns_direct_job(id)
            || self
                .left_remote_entity()
                .is_some_and(|l| l.read(cx).owns_direct_job(id))
        {
            let _ = self.remove_direct_transfer(id, cx);
            if !self.has_any_history_rows(cx) {
                self.queue_history_open = false;
            }
            return;
        }
        if !self.owns_transfer(id)
            && let Some(left) = self.left_remote_entity()
        {
            let removed = left.update(cx, |child, cx| {
                let ok = remove_single_row(
                    &mut child.transfers,
                    &mut child.queue_expanded_history,
                    child.engine.as_deref(),
                    id,
                );
                if ok {
                    child.sync_install_state();
                    child.forget_finished_batches();
                    cx.notify();
                }
                ok
            });
            if removed {
                self.queue_expanded_history.remove(&id);
                if !self.has_any_history_rows(cx) {
                    self.queue_history_open = false;
                }
                self.say(t(SftpMsg::TransferRemoved));
                cx.notify();
            }
            return;
        }
        if remove_single_row(
            &mut self.transfers,
            &mut self.queue_expanded_history,
            self.engine.as_deref(),
            id,
        ) {
            if !self.has_any_history_rows(cx) {
                self.queue_history_open = false;
            }
            self.sync_install_state();
            self.forget_finished_batches();
            self.say(t(SftpMsg::TransferRemoved));
            cx.notify();
        }
    }

    /// 复制传输目标路径到剪贴板。
    pub(super) fn copy_transfer_path(&mut self, path: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(::gpui::ClipboardItem::new_string(path));
        self.say(t(SftpMsg::TransferPathCopied));
        cx.notify();
    }

    fn has_any_history_rows(&self, cx: &gpui::App) -> bool {
        let own = self
            .transfers
            .iter()
            .any(|row| super::queue::is_history_row(&row.facts()));
        if own {
            return true;
        }
        self.left_remote_entity().is_some_and(|left| {
            left.read(cx)
                .transfers
                .iter()
                .any(|row| super::queue::is_history_row(&row.facts()))
        })
    }

    /// 清除历史组（核对一致的已完成、已取消、已跳过）；失败与核对不一致的行留着，
    /// 引擎里还在跑的任务（例如刚点了重试）也留着。双服务器模式下两边引擎的历史一并清。
    pub(super) fn clear_finished(&mut self, cx: &mut Context<Self>) {
        let mut removed = clear_history_rows(
            &mut self.transfers,
            &mut self.queue_expanded_history,
            self.engine.as_deref(),
        );
        let live_ids: HashSet<TransferId> = self.transfers.iter().map(|r| r.id).collect();
        self.direct_jobs.retain(|id, _| live_ids.contains(id));
        if let Some(left) = self.left_remote_entity() {
            let expanded = &mut self.queue_expanded_history;
            let left_removed = left.update(cx, |child, cx| {
                let count =
                    clear_history_rows(&mut child.transfers, expanded, child.engine.as_deref());
                if count > 0 {
                    let child_ids: HashSet<TransferId> =
                        child.transfers.iter().map(|r| r.id).collect();
                    child.direct_jobs.retain(|id, _| child_ids.contains(id));
                    child.sync_install_state();
                    child.forget_finished_batches();
                    cx.notify();
                }
                count
            });
            removed += left_removed;
        }
        if !self.has_any_history_rows(cx) {
            self.queue_history_open = false;
        }
        self.sync_install_state();
        self.forget_finished_batches();
        self.say(if removed > 0 {
            let count = crate::i18n::count(
                removed as u64,
                t(SftpMsg::TransferClearedSuffix),
                "finished task",
                "finished tasks",
            );
            format!("{}{count}", t(SftpMsg::TransferClearedPrefix))
        } else {
            t(SftpMsg::TransferNothingCleared).to_owned()
        });
        cx.notify();
    }

    // ---- 同名文件面板 ----

    /// 把重命名输入框预填成引擎建议的新名字（面板显示新一条提问时调用）。
    pub(super) fn prefill_conflict_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self
            .conflicts
            .front()
            .map(|prompt| file_name(&prompt.info.suggested_target))
            .unwrap_or_default();
        self.conflict_name_input
            .update(cx, |state, cx| state.set_value(value, window, cx));
    }

    /// 同名文件面板的单个回答：把这个文件的选择交给引擎，再显示下一个提问。
    /// 重命名的新名字不合格、或者要续传但这一对不能续传时，提问留在面板上，状态栏说明原因。
    pub(super) fn answer_conflict(
        &mut self,
        action: ConflictAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.conflicts.front() else {
            return;
        };
        if action == ConflictAction::Resume && !prompt.info.can_resume {
            self.warn(t(SftpMsg::TransferCannotResume));
            cx.notify();
            return;
        }
        let typed = self.conflict_name_input.read(cx).value().to_string();
        let decision = match conflict_decision(action, prompt.info.direction, &typed) {
            Ok(decision) => decision,
            Err(message) => {
                self.warn(format!(
                    "{}{message}",
                    t(SftpMsg::TransferRenameInvalidPrefix)
                ));
                cx.notify();
                return;
            }
        };
        let Some(prompt) = self.conflicts.pop_front() else {
            return;
        };
        let target_name = file_name(&prompt.info.target);
        if let Some(resolver) = &self.resolver {
            let _ = resolver.respond(prompt.id, decision);
        }
        // 下一个提问多半是别的文件：输入框换成它的建议名，免得留着旧名字误按"重命名"。
        self.prefill_conflict_name(window, cx);
        let label = conflict_action_label(action);
        let waiting = self.conflicts.len();
        self.say(if waiting == 0 {
            format!(
                "{}{label} {target_name}",
                t(SftpMsg::TransferConflictPrefix)
            )
        } else {
            format!(
                "{}{label} {target_name}{}{waiting}{}",
                t(SftpMsg::TransferConflictPrefix),
                t(SftpMsg::TransferConflictMorePrefix),
                t(SftpMsg::TransferConflictMoreSuffix)
            )
        });
        cx.notify();
    }

    /// 「全部覆盖 / 全部跳过」：只对**当前这一批**（这次提交）有效——这一批里正在等的提问一起
    /// 回答，这一批后面的冲突也不再问；别的批次、以后的提交照常问。
    pub(super) fn answer_all_conflicts(
        &mut self,
        action: ConflictAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(front) = self.conflicts.front() else {
            return;
        };
        let (batch, job) = (front.info.batch, front.info.job);
        if let Some(resolver) = &self.resolver {
            resolver.respond_scope(action, batch, job);
        }
        let before = self.conflicts.len();
        self.conflicts
            .retain(|p: &ConflictPrompt| !same_scope(batch, job, p.info.batch, p.info.job));
        let count = before - self.conflicts.len();
        self.prefill_conflict_name(window, cx);
        self.say(format!(
            "{}{}{}{count}{}",
            t(SftpMsg::TransferConflictPrefix),
            conflict_action_label(action),
            t(SftpMsg::TransferConflictApplyAllMiddle),
            t(SftpMsg::TransferConflictApplyAllSuffix)
        ));
        cx.notify();
    }

    // ---- 暂停钩子 ----

    /// `ZEETERM_SFTP_PAUSE_MS` 从 Ready 开始计时（首条目录回来之后才有任务可暂停）。
    pub(super) fn arm_pause_hook(&mut self) {
        let Some(ms) = self.pause_hook_ms else {
            return;
        };
        self.pause_hook_deadline = Instant::now().checked_add(Duration::from_millis(ms));
    }

    /// 暂停钩子的心跳：到点先暂停，2 秒后再继续。返回是否改动了任务。
    ///
    /// 只用界面上可暂停的那批行（已经结束 / 已暂停的不重复按），
    /// 这样大文件测试里正在传、还在排队、正在重连的任务都会被按到。
    pub(super) fn tick_pause_hook(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(deadline) = self.pause_hook_deadline else {
            return false;
        };
        if Instant::now() < deadline {
            return false;
        }
        if self.pause_hook_resuming {
            self.pause_hook_deadline = None;
            self.pause_hook_resuming = false;
            self.pause_hook_ms = None;
            self.apply_pause_hook(false, cx);
        } else {
            self.pause_hook_resuming = true;
            self.pause_hook_deadline = Some(Instant::now() + Duration::from_secs(2));
            self.apply_pause_hook(true, cx);
        }
        true
    }

    /// 暂停钩子的批量动作：`pause = true` 暂停可暂停的行，否则继续刚暂停的那批任务。
    fn apply_pause_hook(&mut self, pause: bool, cx: &mut Context<Self>) {
        let Some(engine) = &self.engine else {
            return;
        };
        let mut accepted = 0usize;
        if pause {
            self.pause_hook_ids.clear();
            for row in &self.transfers {
                if !can_pause(&row.state) {
                    continue;
                }
                if engine.pause(row.id) {
                    self.pause_hook_ids.push(row.id);
                    accepted += 1;
                }
            }
        } else {
            // 按任务号继续，不按行状态：暂停请求和界面收到的 `Paused` 之间可能差一拍。
            for id in std::mem::take(&mut self.pause_hook_ids) {
                if engine.resume(id) {
                    accepted += 1;
                }
            }
        }
        self.say(if pause {
            format!(
                "{}{accepted}{}",
                t(SftpMsg::TransferAutoPausePrefix),
                t(SftpMsg::TransferAutoCountSuffix)
            )
        } else {
            format!(
                "{}{accepted}{}",
                t(SftpMsg::TransferAutoResumePrefix),
                t(SftpMsg::TransferAutoCountSuffix)
            )
        });
        cx.notify();
    }
}

#[cfg(test)]
mod reveal_tests {
    use std::collections::HashSet;

    use zeeterm_core::sftp::transfer::{Direction, TransferState};

    use super::super::TransferRow;
    use super::{clear_history_rows, remove_single_row, reveal_local_path};

    fn make_row(id: u64, state: TransferState, done: u64, total: u64) -> TransferRow {
        let mut row = TransferRow::new(
            id,
            format!("file-{id}.bin"),
            Direction::Download,
            None,
            format!("/srv/file-{id}.bin"),
            format!("C:\\tmp\\file-{id}.bin"),
        );
        row.state = state;
        row.done_files = 1;
        row.total_files = 1;
        row.done_bytes = done;
        row.total_bytes = total;
        row
    }

    #[test]
    fn reveal_prefers_existing_file_and_falls_back_to_parent_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let existing = dir.path().join("downloaded.zip");
        std::fs::write(&existing, b"ok").unwrap();
        assert_eq!(
            reveal_local_path(&existing.display().to_string()),
            Some(existing)
        );
        let renamed_away = dir.path().join("missing.zip");
        assert_eq!(
            reveal_local_path(&renamed_away.display().to_string()),
            Some(dir.path().to_path_buf())
        );
        assert_eq!(reveal_local_path("   "), None);
    }

    #[test]
    fn clear_history_keeps_failed_and_reconcile_mismatch_and_drops_expanded_state() {
        let mut rows = vec![
            make_row(1, TransferState::Running, 50, 100),
            make_row(2, TransferState::Done, 100, 100),
            make_row(3, TransferState::Failed("network".into()), 20, 100),
            make_row(4, TransferState::Done, 80, 100), // 核对不一致：必须留着
            make_row(5, TransferState::Cancelled, 0, 100),
            make_row(6, TransferState::Skipped, 0, 100),
        ];
        let mut expanded: HashSet<u64> = [2, 4, 5].into_iter().collect();

        let removed = clear_history_rows(&mut rows, &mut expanded, None);
        assert_eq!(removed, 3, "只清 Done(一致)、Cancelled、Skipped");
        let ids: Vec<u64> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![1, 3, 4], "进行中、失败、核对不一致都要留着");
        assert!(
            !expanded.contains(&2) && !expanded.contains(&5),
            "清掉的行展开状态一起清"
        );
        assert!(expanded.contains(&4));
    }

    #[test]
    fn remove_single_row_removes_only_terminal_rows() {
        let mut rows = vec![
            make_row(10, TransferState::Running, 50, 100),
            make_row(11, TransferState::Failed("err".into()), 0, 100),
            make_row(12, TransferState::Done, 50, 100), // 核对不一致
        ];
        let mut expanded: HashSet<u64> = [11, 12].into_iter().collect();

        assert!(!remove_single_row(&mut rows, &mut expanded, None, 10));
        assert!(remove_single_row(&mut rows, &mut expanded, None, 11));
        assert!(remove_single_row(&mut rows, &mut expanded, None, 12));
        let ids: Vec<u64> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![10]);
        assert!(expanded.is_empty());
    }

    #[test]
    fn renamed_transfers_show_the_landed_path_but_retry_keeps_the_original_target() {
        use zeeterm_core::sftp::transfer::ProgressReport;

        let report = |id: u64, direction: Direction, state: TransferState, landed: Option<&str>| {
            ProgressReport {
                id,
                direction,
                state,
                total_files: 1,
                done_files: 1,
                skipped_files: 0,
                skipped_bytes: 0,
                total_bytes: 3,
                done_bytes: 3,
                speed_bps: 0,
                eta_secs: None,
                current: None,
                landed_target: landed.map(str::to_owned),
                notes: Vec::new(),
            }
        };

        // 改名下载：保存至 / 打开文件夹 / 复制路径都指向新文件。
        let mut down = make_row(30, TransferState::Running, 0, 3);
        down.apply(&report(
            30,
            Direction::Download,
            TransferState::Done,
            Some("C:\\tmp\\file-30 (2).bin"),
        ));
        assert_eq!(down.shown_target(), "C:\\tmp\\file-30 (2).bin");
        assert_eq!(down.target, "C:\\tmp\\file-30.bin", "原目标留着");
        // 重试 / 重新提交仍用原来的目标。
        let Ok(plan) = super::plan_resubmit(&down) else {
            panic!("应当可以重新提交");
        };
        assert_eq!(plan.job.target, "C:\\tmp\\file-30.bin");
        down.apply(&report(
            30,
            Direction::Download,
            TransferState::Queued,
            None,
        ));
        assert_eq!(
            down.shown_target(),
            "C:\\tmp\\file-30.bin",
            "重试时回到原目标"
        );

        // 改名上传：上传至显示新名字。
        let mut up = TransferRow::new(
            31,
            "a.bin".to_owned(),
            Direction::Upload,
            None,
            "C:\\tmp\\a.bin".to_owned(),
            "/srv/a.bin".to_owned(),
        );
        up.apply(&report(
            31,
            Direction::Upload,
            TransferState::Done,
            Some("/srv/a (2).bin"),
        ));
        assert_eq!(up.shown_target(), "/srv/a (2).bin");

        // 没改名：就是原目标。
        let mut plain = make_row(32, TransferState::Running, 0, 3);
        plain.apply(&report(
            32,
            Direction::Download,
            TransferState::Done,
            Some("C:\\tmp\\file-32.bin"),
        ));
        assert_eq!(plain.shown_target(), plain.target);
    }

    #[test]
    fn retrying_resets_started_clock_and_clears_cancelling_flag() {
        use std::time::{Duration, Instant};
        use zeeterm_core::sftp::transfer::ProgressReport;

        let mut row = make_row(20, TransferState::Running, 10, 100);
        row.started = Instant::now() - Duration::from_secs(120);
        row.cancelling = true;

        let cancelled = ProgressReport {
            id: 20,
            direction: Direction::Download,
            state: TransferState::Cancelled,
            total_files: 1,
            done_files: 0,
            skipped_files: 0,
            skipped_bytes: 0,
            total_bytes: 100,
            done_bytes: 10,
            speed_bps: 0,
            eta_secs: None,
            current: None,
            landed_target: None,
            notes: Vec::new(),
        };
        row.apply(&cancelled);
        assert!(!row.cancelling, "到达终态后解除取消锁定");
        assert!(row.finished.is_some());
        let old_started = row.started;

        // 重试回到 Queued：开始时间重算，不再把上一轮的 120 秒算进来。
        let retried = ProgressReport {
            state: TransferState::Queued,
            done_bytes: 0,
            ..cancelled
        };
        row.apply(&retried);
        assert!(row.finished.is_none());
        assert!(row.started > old_started, "重试必须重置 started");
    }
}
