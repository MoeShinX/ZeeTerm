//! 传输队列的显示规则（归组、表头计数、全部完成总结、速度、剩余时间、完成后的对账一句话）。

use std::time::{Duration, Instant};

use zeeterm_core::error::{Reason, reason_keys};
use zeeterm_core::sftp::direct_copy::DirectJobState;
use zeeterm_core::sftp::transfer::TransferState;

use super::props::size_long;
use crate::i18n::{Msg, t};

/// 本文件（传输队列归组与计数）自己的文案。
#[derive(Clone, Copy, Debug)]
enum QueueMsg {
    StatActive,
    StatNeedsAnswer,
    StatFailed,
    StatPaused,
    StatWaiting,
    StatDone,
    StatCancelled,
    StatSkipped,
    AllDonePrefix,
    AllDoneItemSuffix,
    HistorySkippedSuffix,
    RowSkippedPrefix,
    RowSkippedSuffix,
    RecentPrefix,
    DurationUnderOneSecond,
    ReconcileTransferredPrefix,
    ReconcileSkippedMiddle,
    ReconcileSkippedFileSuffix,
    SizeUnverifiedSuffix,
}

impl Msg for QueueMsg {
    fn zh(&self) -> &'static str {
        match *self {
            Self::StatActive => "进行中 ",
            Self::StatNeedsAnswer => "待确认 ",
            Self::StatFailed => "失败 ",
            Self::StatPaused => "已暂停 ",
            Self::StatWaiting => "等待 ",
            Self::StatDone => "已完成 ",
            Self::StatCancelled => "已取消 ",
            Self::StatSkipped => "已跳过 ",
            Self::AllDonePrefix => "全部完成 · ",
            Self::AllDoneItemSuffix => " 项",
            Self::HistorySkippedSuffix => " 项有跳过的内容",
            Self::RowSkippedPrefix => "跳过 ",
            Self::RowSkippedSuffix => " 个",
            Self::RecentPrefix => "最近：",
            Self::DurationUnderOneSecond => "<1 秒",
            Self::ReconcileTransferredPrefix => "传了 ",
            Self::ReconcileSkippedMiddle => "，跳过 ",
            Self::ReconcileSkippedFileSuffix => " 个文件",
            Self::SizeUnverifiedSuffix => "，服务器没有提供源文件大小，未核对",
        }
    }

    fn en(&self) -> &'static str {
        match *self {
            Self::StatActive => "Active ",
            Self::StatNeedsAnswer => "Needs answer ",
            Self::StatFailed => "Failed ",
            Self::StatPaused => "Paused ",
            Self::StatWaiting => "Waiting ",
            Self::StatDone => "Done ",
            Self::StatCancelled => "Cancelled ",
            Self::StatSkipped => "Skipped ",
            Self::AllDonePrefix => "All done · ",
            Self::AllDoneItemSuffix => " items",
            Self::HistorySkippedSuffix => " with skipped entries",
            Self::RowSkippedPrefix => "Skipped ",
            Self::RowSkippedSuffix => "",
            Self::RecentPrefix => "Latest: ",
            Self::DurationUnderOneSecond => "<1s",
            Self::ReconcileTransferredPrefix => "transferred ",
            Self::ReconcileSkippedMiddle => ", skipped ",
            Self::ReconcileSkippedFileSuffix => " files",
            Self::SizeUnverifiedSuffix => {
                "; the server did not report the source size, not verified"
            }
        }
    }
}

/// 一行传输的显示数据（从 `TransferRow` 取出来，方便单测）。
#[derive(Debug, Clone)]
pub(super) struct RowFacts<'a> {
    pub(super) state: &'a TransferState,
    pub(super) total_files: u64,
    pub(super) done_files: u64,
    pub(super) skipped_files: u64,
    pub(super) skipped_bytes: u64,
    pub(super) total_bytes: u64,
    pub(super) done_bytes: u64,
    pub(super) speed_bps: u64,
    pub(super) finished: Option<Instant>,
    pub(super) skipped_notes: usize,
    /// 传输时服务器没有给源大小（引擎写了 `XFER_NOTE_SIZE_UNVERIFIED`）：对账不写「字节数与源一致」。
    pub(super) size_unverified: bool,
    /// 直传行专属状态（U80：按直传状态表归组与计数，`None` 表示普通 SFTP / 本机中转任务）。
    pub(super) direct: Option<super::direct_ui::DirectRowFacts>,
    /// 直传收尾核对通过时的数量与总大小摘要（严格只写核对过数量和大小，不写内容已校验）。
    pub(super) direct_verified_summary: Option<&'a str>,
}

/// 按 `Reason::key()` 数出规划/遍历阶段的跳过说明条数（只计 3 个 `XFER_NOTE_SKIPPED_*`，
/// 不计 `XFER_NOTE_SKIP_EXISTING`，避免和 `skipped_files` 重复计数）。
pub(super) fn count_skipped_notes(notes: &[Reason]) -> usize {
    notes
        .iter()
        .filter(|note| {
            matches!(
                note.key(),
                reason_keys::XFER_NOTE_SKIPPED_LINK
                    | reason_keys::XFER_NOTE_SKIPPED_SYMLINK
                    | reason_keys::XFER_NOTE_SKIPPED_NON_UTF8
            )
        })
        .count()
}

/// 这一行总共跳过了多少项（目标已存在跳过的文件数 + 规划/遍历跳过的链接与非 UTF-8 条数）。
pub(super) fn row_skipped_count(row: &RowFacts<'_>) -> usize {
    (row.skipped_files as usize).saturating_add(row.skipped_notes)
}

/// 说明里有没有「服务器没有提供源文件大小，未核对」（按 `Reason::key()` 判断，不匹配译文）。
pub(super) fn has_unverified_size(notes: &[Reason]) -> bool {
    notes
        .iter()
        .any(|note| note.key() == reason_keys::XFER_NOTE_SIZE_UNVERIFIED)
}

/// 队列显示分组顺序：1 需要处理 → 2 进行中 → 3 暂停/等重连 → 4 排队 → 5 历史（默认收起）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum QueueGroup {
    Attention,
    Active,
    PausedOrReconnect,
    Queued,
    History,
}

/// 这一行归到哪一组。
pub(super) fn row_group(row: &RowFacts<'_>) -> QueueGroup {
    if let Some(d) = &row.direct {
        if d.process_stop_unconfirmed {
            return QueueGroup::Attention;
        }
        return match &d.state {
            DirectJobState::NeedsAttention(_) => QueueGroup::Attention,
            DirectJobState::Probing
            | DirectJobState::Preparing
            | DirectJobState::Transferring
            | DirectJobState::Verifying
            | DirectJobState::Cancelling => QueueGroup::Active,
            DirectJobState::StatusUnknown => QueueGroup::PausedOrReconnect,
            DirectJobState::Queued => QueueGroup::Queued,
            DirectJobState::Done | DirectJobState::Cancelled | DirectJobState::Skipped => {
                QueueGroup::History
            }
        };
    }
    match row.state {
        TransferState::Failed(_) | TransferState::WaitingConflict => QueueGroup::Attention,
        TransferState::Done if reconcile_is_mismatch(row) => QueueGroup::Attention,
        TransferState::Planning | TransferState::Running => QueueGroup::Active,
        TransferState::Paused | TransferState::WaitingReconnect => QueueGroup::PausedOrReconnect,
        TransferState::Queued => QueueGroup::Queued,
        TransferState::Done | TransferState::Cancelled | TransferState::Skipped => {
            QueueGroup::History
        }
    }
}

/// 这一行是否属于历史组（「清除历史」只清这一组）。
pub(super) fn is_history_row(row: &RowFacts<'_>) -> bool {
    row_group(row) == QueueGroup::History
}

/// 按组归类后的原始下标：绝不重排底层 `self.transfers`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GroupedQueue {
    /// 前 4 组（需要处理 / 进行中 / 暂停与等重连 / 排队），按组顺序、组内按加入顺序。
    pub(super) visible: Vec<usize>,
    /// 第 5 组（历史）的条数（收起时也能用来判断是否显示历史行）。
    pub(super) history_count: usize,
    /// 展开时按完成时间倒序排好的历史下标；收起时为空（不排序、不分配）。
    pub(super) history: Vec<usize>,
    /// 历史组里最近完成的一条 `Done` 的原始下标（用于「最近：文件名」）。
    pub(super) latest_done: Option<usize>,
}

/// 计算显示顺序，返回原始下标切片。`expand_history = false` 时历史组不排序，
/// 只在单次扫描中找出条数和最近完成的一条 `Done`。
pub(super) fn group_rows(rows: &[RowFacts<'_>], expand_history: bool) -> GroupedQueue {
    let mut attention = Vec::new();
    let mut active = Vec::new();
    let mut paused = Vec::new();
    let mut queued = Vec::new();
    let mut history = Vec::new();
    let mut history_count = 0usize;
    let mut latest_done: Option<usize> = None;

    for (index, row) in rows.iter().enumerate() {
        match row_group(row) {
            QueueGroup::Attention => attention.push(index),
            QueueGroup::Active => active.push(index),
            QueueGroup::PausedOrReconnect => paused.push(index),
            QueueGroup::Queued => queued.push(index),
            QueueGroup::History => {
                history_count += 1;
                let is_done = match &row.direct {
                    Some(d) => d.state == DirectJobState::Done,
                    None => matches!(row.state, TransferState::Done),
                };
                if is_done {
                    let is_newer = match latest_done {
                        None => true,
                        Some(prev) => rows[index]
                            .finished
                            .cmp(&rows[prev].finished)
                            .then_with(|| index.cmp(&prev))
                            .is_gt(),
                    };
                    if is_newer {
                        latest_done = Some(index);
                    }
                }
                if expand_history {
                    history.push(index);
                }
            }
        }
    }

    // 只有历史组展开时才按完成时间倒序排序（完成时间相同或缺失时，后加入的排前面）。
    if expand_history {
        history.sort_by(|&a, &b| {
            rows[b]
                .finished
                .cmp(&rows[a].finished)
                .then_with(|| b.cmp(&a))
        });
    }

    let mut visible =
        Vec::with_capacity(attention.len() + active.len() + paused.len() + queued.len());
    visible.extend(attention);
    visible.extend(active);
    visible.extend(paused);
    visible.extend(queued);

    GroupedQueue {
        visible,
        history_count,
        history,
        latest_done,
    }
}

/// 表头计数项的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatKind {
    Active,
    NeedsAnswer,
    Failed,
    Paused,
    Waiting,
    Done,
    Cancelled,
    Skipped,
}

/// 表头计数项的文字语义色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatTone {
    Accent,
    Caution,
    Danger,
    Muted,
}

/// 表头里一条非零状态计数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StatItem {
    pub(super) kind: StatKind,
    pub(super) count: usize,
}

impl StatItem {
    pub(super) fn tone(self) -> StatTone {
        match self.kind {
            StatKind::Active => StatTone::Accent,
            StatKind::NeedsAnswer => StatTone::Caution,
            StatKind::Failed => StatTone::Danger,
            StatKind::Paused
            | StatKind::Waiting
            | StatKind::Done
            | StatKind::Cancelled
            | StatKind::Skipped => StatTone::Muted,
        }
    }

    pub(super) fn label(self) -> String {
        let prefix = match self.kind {
            StatKind::Active => t(QueueMsg::StatActive),
            StatKind::NeedsAnswer => t(QueueMsg::StatNeedsAnswer),
            StatKind::Failed => t(QueueMsg::StatFailed),
            StatKind::Paused => t(QueueMsg::StatPaused),
            StatKind::Waiting => t(QueueMsg::StatWaiting),
            StatKind::Done => t(QueueMsg::StatDone),
            StatKind::Cancelled => t(QueueMsg::StatCancelled),
            StatKind::Skipped => t(QueueMsg::StatSkipped),
        };
        format!("{prefix}{}", self.count)
    }
}

/// 队列各状态汇总与总速度（表头不再显示总百分比）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct QueueCounts {
    pub(super) active: usize,
    pub(super) needs_answer: usize,
    pub(super) failed: usize,
    pub(super) paused: usize,
    pub(super) waiting: usize,
    pub(super) done: usize,
    pub(super) cancelled: usize,
    pub(super) skipped: usize,
    pub(super) total: usize,
    pub(super) done_with_skipped_notes: usize,
    pub(super) done_bytes_total: u64,
    pub(super) running_speed_bps: u64,
}

impl QueueCounts {
    pub(super) fn from_rows(rows: &[RowFacts<'_>]) -> Self {
        let mut counts = Self {
            active: 0,
            needs_answer: 0,
            failed: 0,
            paused: 0,
            waiting: 0,
            done: 0,
            cancelled: 0,
            skipped: 0,
            total: rows.len(),
            done_with_skipped_notes: 0,
            done_bytes_total: 0,
            running_speed_bps: 0,
        };

        for row in rows {
            if let Some(d) = &row.direct {
                if d.state == DirectJobState::Transferring {
                    counts.running_speed_bps =
                        counts.running_speed_bps.saturating_add(row.speed_bps);
                }
                match &d.state {
                    DirectJobState::Probing
                    | DirectJobState::Preparing
                    | DirectJobState::Transferring
                    | DirectJobState::Verifying
                    | DirectJobState::Cancelling => counts.active += 1,
                    DirectJobState::NeedsAttention(_) => {
                        if d.needs_answer {
                            counts.needs_answer += 1;
                        } else {
                            counts.failed += 1;
                        }
                    }
                    DirectJobState::Queued | DirectJobState::StatusUnknown => counts.waiting += 1,
                    DirectJobState::Done => {
                        counts.done += 1;
                        counts.done_bytes_total = counts
                            .done_bytes_total
                            .saturating_add(row.done_bytes.max(row.total_bytes));
                        if row_skipped_count(row) > 0 {
                            counts.done_with_skipped_notes += 1;
                        }
                    }
                    DirectJobState::Cancelled => counts.cancelled += 1,
                    DirectJobState::Skipped => counts.skipped += 1,
                }
                continue;
            }
            if matches!(row.state, TransferState::Running) {
                counts.running_speed_bps = counts.running_speed_bps.saturating_add(row.speed_bps);
            }
            match row.state {
                TransferState::Planning | TransferState::Running => counts.active += 1,
                TransferState::WaitingConflict => counts.needs_answer += 1,
                TransferState::Failed(_) => counts.failed += 1,
                TransferState::Done if reconcile_is_mismatch(row) => counts.failed += 1,
                TransferState::Paused => counts.paused += 1,
                TransferState::Queued | TransferState::WaitingReconnect => counts.waiting += 1,
                TransferState::Done => {
                    counts.done += 1;
                    counts.done_bytes_total = counts
                        .done_bytes_total
                        .saturating_add(row.done_bytes.max(row.total_bytes));
                    if row_skipped_count(row) > 0 {
                        counts.done_with_skipped_notes += 1;
                    }
                }
                TransferState::Cancelled => counts.cancelled += 1,
                TransferState::Skipped => counts.skipped += 1,
            }
        }

        counts
    }

    /// 只有「非空、全部都是核对一致的 Done、且没有任何跳过内容」时，才写成「全部完成」。
    pub(super) fn is_all_done(&self) -> bool {
        self.total > 0 && self.done == self.total && self.done_with_skipped_notes == 0
    }

    /// 全部完成时的一句话总结：「全部完成 · 13 项 · 6.82 GB」 / "All done · 13 items · 6.82 GB"。
    pub(super) fn all_done_text(&self) -> Option<String> {
        if !self.is_all_done() {
            return None;
        }
        let items = crate::i18n::count(
            self.done as u64,
            t(QueueMsg::AllDoneItemSuffix),
            "item",
            "items",
        );
        Some(format!(
            "{}{items} · {}",
            t(QueueMsg::AllDonePrefix),
            size_long(self.done_bytes_total)
        ))
    }

    fn count_of(&self, kind: StatKind) -> usize {
        match kind {
            StatKind::Active => self.active,
            StatKind::NeedsAnswer => self.needs_answer,
            StatKind::Failed => self.failed,
            StatKind::Paused => self.paused,
            StatKind::Waiting => self.waiting,
            StatKind::Done => self.done,
            StatKind::Cancelled => self.cancelled,
            StatKind::Skipped => self.skipped,
        }
    }

    fn collect_nonzero(&self, order: &[StatKind]) -> Vec<StatItem> {
        order
            .iter()
            .filter_map(|&kind| {
                let count = self.count_of(kind);
                (count > 0).then_some(StatItem { kind, count })
            })
            .collect()
    }

    /// 宽版表头计数（非零才出）。
    pub(super) fn header_stats(&self) -> Vec<StatItem> {
        self.collect_nonzero(&[
            StatKind::Active,
            StatKind::NeedsAnswer,
            StatKind::Failed,
            StatKind::Paused,
            StatKind::Waiting,
            StatKind::Done,
            StatKind::Cancelled,
            StatKind::Skipped,
        ])
    }

    /// `dock` 停靠面板表头：放不下时按「进行中、待确认、失败、等待、已暂停、已完成、其余」保留前 `max_items` 项。
    pub(super) fn dock_stats(&self, max_items: usize) -> Vec<StatItem> {
        let mut items = self.collect_nonzero(&[
            StatKind::Active,
            StatKind::NeedsAnswer,
            StatKind::Failed,
            StatKind::Waiting,
            StatKind::Paused,
            StatKind::Done,
            StatKind::Cancelled,
            StatKind::Skipped,
        ]);
        items.truncate(max_items);
        items
    }

    /// 左侧窄边栏表头：依次取 进行中、待确认、失败 里不为 0 的；三个都是 0 时，显示第一个不为 0 的状态。
    pub(super) fn narrow_stats(&self) -> Vec<StatItem> {
        let primary =
            self.collect_nonzero(&[StatKind::Active, StatKind::NeedsAnswer, StatKind::Failed]);
        if !primary.is_empty() {
            return primary;
        }
        self.collect_nonzero(&[
            StatKind::Waiting,
            StatKind::Paused,
            StatKind::Done,
            StatKind::Cancelled,
            StatKind::Skipped,
        ])
        .into_iter()
        .take(1)
        .collect()
    }

    /// 历史行计数摘要：宽版「已完成 8 · 已取消 1 · 已跳过 1」，窄版只写「已完成 8」（若已完成为 0 则退到第一项非零历史）。
    pub(super) fn history_summary_text(&self, narrow: bool) -> String {
        let items = self.collect_nonzero(&[StatKind::Done, StatKind::Cancelled, StatKind::Skipped]);
        if narrow {
            return items.first().map(|item| item.label()).unwrap_or_default();
        }
        items
            .into_iter()
            .map(|item| item.label())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// 历史行上的警示提示：「N 项有跳过的内容」。
    pub(super) fn history_skipped_text(&self) -> Option<String> {
        if self.done_with_skipped_notes == 0 {
            return None;
        }
        Some(crate::i18n::count(
            self.done_with_skipped_notes as u64,
            t(QueueMsg::HistorySkippedSuffix),
            "item has skipped entries",
            "items have skipped entries",
        ))
    }
}

/// 历史行「最近：文件名」。
pub(super) fn recent_done_text(name: &str) -> String {
    format!("{}{name}", t(QueueMsg::RecentPrefix))
}

/// 展开后的历史记录行上「跳过 N 个」标记。
pub(super) fn row_skipped_label(skipped_count: usize) -> Option<String> {
    if skipped_count == 0 {
        return None;
    }
    Some(format!(
        "{}{skipped_count}{}",
        t(QueueMsg::RowSkippedPrefix),
        t(QueueMsg::RowSkippedSuffix)
    ))
}

/// 展开后的历史单行里用的紧凑用时。
pub(super) fn elapsed_compact(elapsed: Option<Duration>) -> String {
    let Some(elapsed) = elapsed else {
        return String::new();
    };
    let secs = elapsed.as_secs();
    if secs == 0 {
        t(QueueMsg::DurationUnderOneSecond).to_owned()
    } else {
        eta_text(Some(secs))
    }
}

/// 这一行的进度百分比（0~100）。
pub(super) fn row_percent(state: &TransferState, done: u64, total: u64) -> f32 {
    if total > 0 {
        ((done as f64 / total as f64) * 100.0).min(100.0) as f32
    } else if matches!(state, TransferState::Done) {
        100.0
    } else {
        0.0
    }
}

pub(super) fn speed_text(bytes_per_second: u64) -> String {
    format!("{}/s", size_long(bytes_per_second))
}

/// 剩余时间：不到 1 分钟写秒，之后分秒，再之后时分。
pub(super) fn eta_text(seconds: Option<u64>) -> String {
    match seconds {
        None => "—".to_owned(),
        Some(s) if s < 60 => format!("{}{}", s.max(1), t(super::SftpMsg::EtaSecondUnit)),
        Some(s) if s < 3600 => format!(
            "{}{}{}{}",
            s / 60,
            t(super::SftpMsg::EtaMinuteUnit),
            s % 60,
            t(super::SftpMsg::EtaSecondUnit)
        ),
        Some(s) => format!(
            "{}{}{}{}",
            s / 3600,
            t(super::SftpMsg::EtaHourUnit),
            s % 3600 / 60,
            t(super::SftpMsg::EtaMinuteTail)
        ),
    }
}

/// 传完之后的对账一句话：几个文件、多少字节、和源是否一致（有跳过文件时分别写明传了多少、跳过几个）、
/// 用时和平均速度。只在“已完成”的行上给；扣掉跳过字节后仍对不上要明说。
pub(super) fn reconcile_summary(row: &RowFacts<'_>, elapsed: Option<Duration>) -> Option<String> {
    if let Some(d) = &row.direct {
        if d.state != DirectJobState::Done {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(summary) = row.direct_verified_summary {
            parts.push(summary.to_owned());
        }
        if let Some(elapsed) = elapsed {
            let seconds = elapsed.as_secs_f64();
            if seconds < 1.0 {
                parts.push(t(super::SftpMsg::QueueTimeUnderOneSecond).to_owned());
            } else if row.done_bytes > 0 {
                parts.push(format!(
                    "{}{}{}{}",
                    t(super::SftpMsg::QueueTimePrefix),
                    seconds.round() as u64,
                    t(super::SftpMsg::QueueTimeAvgMiddle),
                    speed_text((row.done_bytes as f64 / seconds) as u64)
                ));
            } else {
                parts.push(format!(
                    "{}{}{}",
                    t(super::SftpMsg::QueueTimePrefix),
                    seconds.round() as u64,
                    t(super::SftpMsg::QueueTimeSuffix)
                ));
            }
        }
        return (!parts.is_empty()).then(|| parts.join(t(super::SftpMsg::QueuePartSeparator)));
    }
    if !matches!(row.state, TransferState::Done) {
        return None;
    }
    let mut parts = Vec::new();
    if row.total_files > 1 {
        parts.push(if row.done_files == row.total_files {
            format!("{}{}", row.total_files, t(super::SftpMsg::QueueFilesSuffix))
        } else {
            format!(
                "{}{}{}{}",
                t(super::SftpMsg::QueueFilesMismatchPrefix),
                row.done_files,
                t(super::SftpMsg::QueueFilesMismatchMiddle),
                row.total_files
            )
        });
    }
    let accounted = row.done_bytes.saturating_add(row.skipped_bytes);
    let bytes_ok = row.total_bytes == 0 || accounted == row.total_bytes;
    let skipped_files_text = (row.skipped_files > 0).then(|| {
        let files = crate::i18n::count(
            row.skipped_files,
            t(QueueMsg::ReconcileSkippedFileSuffix),
            "file",
            "files",
        );
        format!("{}{files}", t(QueueMsg::ReconcileSkippedMiddle))
    });
    parts.push(if let Some(skipped_tail) = skipped_files_text {
        if bytes_ok {
            format!(
                "{}{}{skipped_tail}",
                t(QueueMsg::ReconcileTransferredPrefix),
                size_long(row.done_bytes)
            )
        } else {
            format!(
                "{}{}{}{}{skipped_tail}",
                t(super::SftpMsg::QueueBytesMismatchPrefix),
                size_long(row.done_bytes),
                t(super::SftpMsg::QueueBytesMismatchMiddle),
                size_long(row.total_bytes)
            )
        }
    } else if bytes_ok && row.size_unverified {
        // 没有源大小可对：只写传了多少，并说明未核对（U79 S4）。
        format!(
            "{}{}",
            size_long(row.done_bytes),
            t(QueueMsg::SizeUnverifiedSuffix)
        )
    } else if bytes_ok {
        format!(
            "{}{}",
            size_long(row.done_bytes.max(row.total_bytes)),
            t(super::SftpMsg::QueueBytesMatchSuffix)
        )
    } else {
        format!(
            "{}{}{}{}",
            t(super::SftpMsg::QueueBytesMismatchPrefix),
            size_long(row.done_bytes),
            t(super::SftpMsg::QueueBytesMismatchMiddle),
            size_long(row.total_bytes)
        )
    });
    if let Some(elapsed) = elapsed {
        let seconds = elapsed.as_secs_f64();
        if seconds < 1.0 {
            parts.push(t(super::SftpMsg::QueueTimeUnderOneSecond).to_owned());
        } else if row.done_bytes > 0 {
            parts.push(format!(
                "{}{}{}{}",
                t(super::SftpMsg::QueueTimePrefix),
                seconds.round() as u64,
                t(super::SftpMsg::QueueTimeAvgMiddle),
                speed_text((row.done_bytes as f64 / seconds) as u64)
            ));
        } else {
            parts.push(format!(
                "{}{}{}",
                t(super::SftpMsg::QueueTimePrefix),
                seconds.round() as u64,
                t(super::SftpMsg::QueueTimeSuffix)
            ));
        }
    }
    let prefix = if row.size_unverified && bytes_ok {
        ""
    } else {
        t(super::SftpMsg::QueueReconciledPrefix)
    };
    Some(format!(
        "{prefix}{}",
        parts.join(t(super::SftpMsg::QueuePartSeparator))
    ))
}

/// 对账有没有出问题（界面用警示色画）。有跳过的文件时按 `done_bytes + skipped_bytes == total_bytes` 核对；
/// 扣掉跳过字节后仍对不上照样算异常。
pub(super) fn reconcile_is_mismatch(row: &RowFacts<'_>) -> bool {
    if let Some(d) = &row.direct {
        return matches!(
            &d.state,
            DirectJobState::NeedsAttention(r) if r.key() == reason_keys::DIRECT_VERIFY_MISMATCH
        );
    }
    matches!(row.state, TransferState::Done)
        && ((row.total_files > 1 && row.done_files != row.total_files)
            || (row.total_bytes > 0
                && row.done_bytes.saturating_add(row.skipped_bytes) != row.total_bytes))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zeeterm_core::error::{Reason, reason_keys};
    use zeeterm_core::sftp::transfer::TransferState;

    use super::{
        QueueCounts, QueueGroup, RowFacts, StatKind, StatTone, count_skipped_notes,
        elapsed_compact, eta_text, group_rows, is_history_row, recent_done_text,
        reconcile_is_mismatch, reconcile_summary, row_group, row_percent, row_skipped_count,
        row_skipped_label, speed_text,
    };

    fn facts(state: &TransferState, files: (u64, u64), bytes: (u64, u64)) -> RowFacts<'_> {
        RowFacts {
            state,
            done_files: files.0,
            total_files: files.1,
            skipped_files: 0,
            skipped_bytes: 0,
            done_bytes: bytes.0,
            total_bytes: bytes.1,
            speed_bps: 0,
            finished: None,
            skipped_notes: 0,
            size_unverified: false,
            direct: None,
            direct_verified_summary: None,
        }
    }

    #[test]
    fn an_unverified_size_never_claims_the_bytes_match() {
        let notes = vec![Reason::new(
            reason_keys::XFER_NOTE_SIZE_UNVERIFIED,
            "/srv/a.bin：服务器没有提供源文件大小，未核对",
        )];
        assert!(super::has_unverified_size(&notes));
        assert!(!super::has_unverified_size(&[]));
        let state = TransferState::Done;
        let mut row = facts(&state, (1, 1), (12_305, 12_305));
        row.size_unverified = true;
        let text = reconcile_summary(&row, None).expect("有对账话");
        assert!(
            !text.contains("字节数与源一致") && !text.contains("bytes match"),
            "{text}"
        );
        assert!(
            text.contains("未核对") || text.contains("not verified"),
            "{text}"
        );
        assert!(!reconcile_is_mismatch(&row));
    }

    #[test]
    fn percent_handles_unknown_totals() {
        assert_eq!(row_percent(&TransferState::Running, 50, 200), 25.0);
        assert_eq!(row_percent(&TransferState::Running, 0, 0), 0.0);
        assert_eq!(row_percent(&TransferState::Done, 0, 0), 100.0);
        assert_eq!(row_percent(&TransferState::Running, 300, 200), 100.0);
    }

    #[test]
    fn speed_and_eta_read_naturally() {
        assert_eq!(speed_text(2048), "2.0 KB/s");
        assert_eq!(eta_text(None), "—");
        assert_eq!(eta_text(Some(0)), "1 秒");
        assert_eq!(eta_text(Some(45)), "45 秒");
        assert_eq!(eta_text(Some(125)), "2 分 5 秒");
        assert_eq!(eta_text(Some(7300)), "2 时 1 分");
        assert_eq!(elapsed_compact(Some(Duration::from_millis(300))), "<1 秒");
        assert_eq!(elapsed_compact(Some(Duration::from_secs(94))), "1 分 34 秒");
    }

    #[test]
    fn a_finished_big_transfer_reports_the_reconciliation() {
        let done = TransferState::Done;
        let row = facts(&done, (3, 3), (64 * 1024 * 1024, 64 * 1024 * 1024));
        let text = reconcile_summary(&row, Some(Duration::from_secs(8))).expect("完成才有");
        assert!(
            text.starts_with("已核对：3 个文件；64.0 MB，字节数与源一致"),
            "{text}"
        );
        assert!(text.contains("用时 8 秒，平均 8.0 MB/s"), "{text}");
        assert!(!reconcile_is_mismatch(&row));
    }

    #[test]
    fn partial_skip_reconciles_cleanly_and_still_catches_real_mismatch() {
        let done = TransferState::Done;
        // 2 个文件共 6 B：1 个跳过（3 B）、1 个传完（3 B）→ 核对通过，不归进失败。
        let mut partial_ok = facts(&done, (2, 2), (3, 6));
        partial_ok.skipped_files = 1;
        partial_ok.skipped_bytes = 3;
        assert!(!reconcile_is_mismatch(&partial_ok));
        assert_eq!(row_group(&partial_ok), QueueGroup::History);
        let text = reconcile_summary(&partial_ok, None).expect("完成才有");
        assert!(text.contains("传了 3 B，跳过 1 个文件"), "{text}");
        assert!(!text.contains("字节数与源一致"), "{text}");

        // 扣掉跳过字节仍然对不上（2 + 3 != 6）：照样算核对不一致、计入失败。
        let mut partial_bad = facts(&done, (2, 2), (2, 6));
        partial_bad.skipped_files = 1;
        partial_bad.skipped_bytes = 3;
        assert!(reconcile_is_mismatch(&partial_bad));
        assert_eq!(row_group(&partial_bad), QueueGroup::Attention);
        let bad_text = reconcile_summary(&partial_bad, None).expect("完成才有");
        assert!(bad_text.contains("字节数对不上"), "{bad_text}");
    }

    #[test]
    fn a_count_mismatch_is_called_out() {
        let done = TransferState::Done;
        let row = facts(&done, (2, 3), (90, 100));
        let text = reconcile_summary(&row, None).expect("完成才有");
        assert!(text.contains("文件数对不上：完成 2 / 共 3"));
        assert!(text.contains("字节数对不上：已传 90 B / 源 100 B"));
        assert!(reconcile_is_mismatch(&row));
    }

    #[test]
    fn unfinished_or_failed_rows_have_no_reconciliation() {
        let failed = TransferState::Failed("x".into());
        assert!(reconcile_summary(&facts(&failed, (0, 1), (0, 1)), None).is_none());
        let run = TransferState::Running;
        assert!(reconcile_summary(&facts(&run, (0, 1), (0, 1)), None).is_none());
        assert!(!reconcile_is_mismatch(&facts(&run, (0, 1), (0, 1))));
    }

    #[test]
    fn very_fast_transfers_do_not_invent_a_speed() {
        let done = TransferState::Done;
        let row = facts(&done, (1, 1), (10, 10));
        let text = reconcile_summary(&row, Some(Duration::from_millis(200))).expect("完成");
        assert!(text.ends_with("用时 不到 1 秒"));
    }

    #[test]
    fn all_ten_states_and_reconcile_mismatch_land_in_expected_groups() {
        let states = [
            (TransferState::Failed("boom".into()), QueueGroup::Attention),
            (TransferState::WaitingConflict, QueueGroup::Attention),
            (TransferState::Planning, QueueGroup::Active),
            (TransferState::Running, QueueGroup::Active),
            (TransferState::Paused, QueueGroup::PausedOrReconnect),
            (
                TransferState::WaitingReconnect,
                QueueGroup::PausedOrReconnect,
            ),
            (TransferState::Queued, QueueGroup::Queued),
            (TransferState::Done, QueueGroup::History),
            (TransferState::Cancelled, QueueGroup::History),
            (TransferState::Skipped, QueueGroup::History),
        ];
        for (state, expected) in &states {
            let row = facts(state, (1, 1), (100, 100));
            assert_eq!(row_group(&row), *expected, "state={state:?}");
            assert_eq!(is_history_row(&row), *expected == QueueGroup::History);
        }
        // Done 但字节或文件数对不上：算「需要处理」，绝不进历史。
        let done = TransferState::Done;
        let bytes_mismatch = facts(&done, (1, 1), (80, 100));
        assert_eq!(row_group(&bytes_mismatch), QueueGroup::Attention);
        assert!(!is_history_row(&bytes_mismatch));
        let files_mismatch = facts(&done, (1, 2), (100, 100));
        assert_eq!(row_group(&files_mismatch), QueueGroup::Attention);
        assert!(!is_history_row(&files_mismatch));
    }

    #[test]
    fn grouping_orders_by_priority_and_sorts_history_only_when_expanded() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let t2 = t0 + Duration::from_secs(2);
        let t3 = t0 + Duration::from_secs(3);

        let queued = TransferState::Queued;
        let done = TransferState::Done;
        let running = TransferState::Running;
        let paused = TransferState::Paused;
        let failed = TransferState::Failed("err".into());
        let conflict = TransferState::WaitingConflict;
        let planning = TransferState::Planning;
        let reconnect = TransferState::WaitingReconnect;
        let cancelled = TransferState::Cancelled;
        let skipped = TransferState::Skipped;

        let mut d_old = facts(&done, (1, 1), (10, 10));
        d_old.finished = Some(t0);
        let mut d_mid = facts(&done, (1, 1), (20, 20));
        d_mid.finished = Some(t2);
        let mut c_new = facts(&cancelled, (0, 1), (0, 10));
        c_new.finished = Some(t3);
        let mut s_early = facts(&skipped, (0, 1), (0, 10));
        s_early.finished = Some(t1);
        let mismatch = facts(&done, (1, 1), (5, 10));

        let rows = [
            facts(&queued, (0, 1), (0, 100)),     // 0: Queued
            d_old,                                // 1: History (t0, Done)
            facts(&running, (0, 1), (50, 100)),   // 2: Active
            facts(&paused, (0, 1), (20, 100)),    // 3: Paused
            facts(&failed, (0, 1), (10, 100)),    // 4: Attention
            s_early,                              // 5: History (t1, Skipped)
            facts(&conflict, (0, 1), (0, 100)),   // 6: Attention
            facts(&planning, (0, 0), (0, 0)),     // 7: Active
            facts(&reconnect, (0, 1), (30, 100)), // 8: PausedOrReconnect
            d_mid,                                // 9: History (t2, Done)
            mismatch,                             // 10: Attention (Done mismatch)
            c_new,                                // 11: History (t3, Cancelled)
        ];

        // 收起时：历史不排序（history 为空），但条数与最近完成一条准确给出。
        let collapsed = group_rows(&rows, false);
        assert_eq!(collapsed.visible, vec![4, 6, 10, 2, 7, 3, 8, 0]);
        assert_eq!(collapsed.history_count, 4);
        assert!(collapsed.history.is_empty());
        assert_eq!(collapsed.latest_done, Some(9));

        // 展开时：按完成时间倒序排好。
        let expanded = group_rows(&rows, true);
        assert_eq!(expanded.visible, vec![4, 6, 10, 2, 7, 3, 8, 0]);
        assert_eq!(expanded.history_count, 4);
        assert_eq!(expanded.history, vec![11, 9, 5, 1]);
        assert_eq!(expanded.latest_done, Some(9));
    }

    #[test]
    fn counts_speed_and_header_views_match_rules() {
        let running = TransferState::Running;
        let planning = TransferState::Planning;
        let conflict = TransferState::WaitingConflict;
        let failed = TransferState::Failed("x".into());
        let paused = TransferState::Paused;
        let queued = TransferState::Queued;
        let reconnect = TransferState::WaitingReconnect;
        let done = TransferState::Done;
        let cancelled = TransferState::Cancelled;
        let skipped = TransferState::Skipped;

        let mut r1 = facts(&running, (0, 1), (40, 100));
        r1.speed_bps = 1_000;
        let mut r2 = facts(&running, (0, 1), (60, 100));
        r2.speed_bps = 2_500;
        let mut p1 = facts(&paused, (0, 1), (10, 100));
        p1.speed_bps = 9_999; // 暂停行的残留速度不计入总速度

        let rows = [
            r1,
            r2,
            facts(&planning, (0, 0), (0, 0)),
            facts(&conflict, (0, 1), (0, 100)),
            facts(&failed, (0, 1), (0, 100)),
            facts(&done, (1, 1), (5, 10)), // 核对不一致算入失败
            p1,
            facts(&queued, (0, 1), (0, 100)),
            facts(&reconnect, (0, 1), (0, 100)),
            facts(&done, (1, 1), (200, 200)),
            facts(&cancelled, (0, 1), (0, 10)),
            facts(&skipped, (0, 1), (0, 10)),
        ];

        let c = QueueCounts::from_rows(&rows);
        assert_eq!(c.active, 3);
        assert_eq!(c.needs_answer, 1);
        assert_eq!(c.failed, 2);
        assert_eq!(c.paused, 1);
        assert_eq!(c.waiting, 2);
        assert_eq!(c.done, 1);
        assert_eq!(c.cancelled, 1);
        assert_eq!(c.skipped, 1);
        assert_eq!(c.running_speed_bps, 3_500);
        assert!(!c.is_all_done());
        assert_eq!(c.all_done_text(), None);

        let full: Vec<(StatKind, StatTone)> = c
            .header_stats()
            .into_iter()
            .map(|s| (s.kind, s.tone()))
            .collect();
        assert_eq!(
            full,
            vec![
                (StatKind::Active, StatTone::Accent),
                (StatKind::NeedsAnswer, StatTone::Caution),
                (StatKind::Failed, StatTone::Danger),
                (StatKind::Paused, StatTone::Muted),
                (StatKind::Waiting, StatTone::Muted),
                (StatKind::Done, StatTone::Muted),
                (StatKind::Cancelled, StatTone::Muted),
                (StatKind::Skipped, StatTone::Muted),
            ]
        );

        // dock 先后：进行中、待确认、失败、等待、已暂停、已完成、其余
        let dock_top4: Vec<StatKind> = c.dock_stats(4).into_iter().map(|s| s.kind).collect();
        assert_eq!(
            dock_top4,
            vec![
                StatKind::Active,
                StatKind::NeedsAnswer,
                StatKind::Failed,
                StatKind::Waiting,
            ]
        );
        // 窄栏表头：依次取 进行中、待确认、失败 里不为 0 的
        let narrow: Vec<StatKind> = c.narrow_stats().into_iter().map(|s| s.kind).collect();
        assert_eq!(
            narrow,
            vec![StatKind::Active, StatKind::NeedsAnswer, StatKind::Failed]
        );
        // 三个都是 0 时，窄栏显示第一个不为 0 的状态
        let fallback_narrow: Vec<StatKind> = QueueCounts::from_rows(&[
            facts(&paused, (0, 1), (0, 10)),
            facts(&done, (1, 1), (10, 10)),
        ])
        .narrow_stats()
        .into_iter()
        .map(|s| s.kind)
        .collect();
        assert_eq!(fallback_narrow, vec![StatKind::Paused]);

        assert_eq!(
            c.history_summary_text(false),
            "已完成 1 · 已取消 1 · 已跳过 1"
        );
        assert_eq!(c.history_summary_text(true), "已完成 1");
        assert_eq!(recent_done_text("release.tar.gz"), "最近：release.tar.gz");
    }

    #[test]
    fn all_done_requires_every_row_clean_and_non_empty() {
        assert!(!QueueCounts::from_rows(&[]).is_all_done());

        let done = TransferState::Done;
        let ok1 = facts(&done, (1, 1), (1024, 1024));
        let ok2 = facts(&done, (2, 2), (2048, 2048));
        let c = QueueCounts::from_rows(&[ok1.clone(), ok2.clone()]);
        assert!(c.is_all_done());
        assert_eq!(
            c.all_done_text().as_deref(),
            Some("全部完成 · 2 项 · 3.0 KB")
        );

        // 只要有一条核对不一致，就不算全部完成。
        let bad_reconcile = facts(&done, (1, 1), (500, 1024));
        assert!(!QueueCounts::from_rows(&[ok1.clone(), bad_reconcile]).is_all_done());

        // 只要有一条是 Done 但有跳过内容（skipped_notes 或 skipped_files），就不算全部完成。
        let mut with_skip = ok1.clone();
        with_skip.skipped_files = 1;
        with_skip.skipped_bytes = 512;
        with_skip.done_bytes = 512;
        with_skip.skipped_notes = 2;
        assert_eq!(row_skipped_count(&with_skip), 3);
        let c_skip = QueueCounts::from_rows(&[ok1.clone(), with_skip]);
        assert!(!c_skip.is_all_done());
        assert_eq!(c_skip.done, 2);
        assert_eq!(c_skip.done_with_skipped_notes, 1);
        assert_eq!(
            c_skip.history_skipped_text().as_deref(),
            Some("1 项有跳过的内容")
        );
        assert_eq!(row_skipped_label(3).as_deref(), Some("跳过 3 个"));

        // 有取消 / 跳过 / 失败 / 进行中都不算全部完成。
        for other in [
            TransferState::Cancelled,
            TransferState::Skipped,
            TransferState::Failed("x".into()),
            TransferState::Queued,
            TransferState::Running,
        ] {
            let row = facts(&other, (0, 1), (0, 10));
            assert!(!QueueCounts::from_rows(&[ok1.clone(), row]).is_all_done());
        }
    }

    #[test]
    fn skipped_notes_exclude_skip_existing_to_avoid_double_counting() {
        let notes = vec![
            Reason::new(reason_keys::XFER_NOTE_SKIPPED_LINK, "任意文字"),
            Reason::new(reason_keys::XFER_NOTE_SKIPPED_SYMLINK, "任意文字"),
            Reason::new(reason_keys::XFER_NOTE_SKIPPED_NON_UTF8, "任意文字"),
            Reason::new(
                reason_keys::XFER_NOTE_SKIP_EXISTING,
                "已由 skipped_files 计数",
            ),
            Reason::new(reason_keys::XFER_NOTE_RENAMED_TO, "跳过两个字不算"),
            Reason::new(reason_keys::XFER_NOTE_RECONNECT, "重连不算"),
        ];
        assert_eq!(count_skipped_notes(&notes), 3);
    }
}
