//! P2 完成记录（Completion Ledger）：按 `(size, mtime, ctime)` 追踪已传文件并在重连/重试前逐项对账。

use std::collections::HashMap;

/// 远端路径的条目类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKindTag {
    File,
    Dir,
    Symlink,
    Special,
}

/// 单个普通文件的紧凑属性快照（40 字节：上万个文件也只占几百 KB）。
///
/// 同时记录 `mtime` 与 `ctime`：即便用户改了文件内容后又用 `touch -t` 把 `mtime` 改回旧值，
/// Linux 内核也会更新 `ctime`，从而准确识别出文件已被改动。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub ctime_sec: i64,
    pub ctime_nsec: u32,
}

/// 任务第一次启动**之前**目标端某相对路径的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreTargetRecord {
    pub kind: EntryKindTag,
    pub file_stamp: Option<FileStamp>,
}

/// 一条已确认传完文件的源/目标成对记录。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerRecord {
    /// 开始传该文件**之前**读到的源文件快照。
    pub source: FileStamp,
    /// 该文件落盘后读到的目标文件快照。
    pub target: FileStamp,
}

/// 开始前已存在的目标同名文件原定策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingFilePolicy {
    /// 覆盖（如文件选了「覆盖」，或目录选了「合并，同名文件覆盖」）。
    Overwrite,
    /// 跳过（如目录选了「合并，同名文件跳过」）。
    Skip,
    /// 尚未授权覆盖（遇到已存在文件需进「需要处理」询问）。
    NeedsPrompt,
}

/// 重试/重连检查发现的目标侧异常变化原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetAnomalyKind {
    /// 上一轮我们传好的文件后来被别人在目标端修改或删改过。
    CompletedTargetModified,
    /// 开始前不存在、也不在我们完成记录里的同名条目突然出现在目标端。
    UnexpectedTargetAppeared,
    /// 开始前已存在的目标文件在传输/断线期间被别人改过（不能沿用之前的「覆盖」）。
    PreExistingTargetModified,
    /// 目标条目的类型发生了变化（例如文件变成了目录，或目录变成了文件/符号链接）。
    TargetTypeChanged,
}

/// 一条需要用户重新确认的目标侧变化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetAnomaly {
    pub rel_path: String,
    pub kind: TargetAnomalyKind,
}

/// 重连或重试前对所有源文件的四分支对账结果（P2「完成记录」第 2、3 条）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetryReconcilePlan {
    /// 两边都没变：算「已完成」（绝不算「跳过」），从本轮 `--files-from` 里去掉。
    pub completed_files: Vec<(String, u64)>,
    /// 源变了、目标还是上一轮我们传的那份：必须**单独跑一次（不带 `--ignore-existing`，带 `--ignore-times`）**，
    /// 并且覆盖前一刻再次核对目标快照仍是 `expected_target`。
    pub modified_source_retransfers: Vec<(String, FileStamp)>,
    /// 没有完成记录、开始前就存在且未变、原策略为「跳过」的文件（计入 `skipped_files`）。
    pub skipped_existing_files: Vec<(String, u64)>,
    /// 正常进本轮主清单传输的文件。
    pub normal_transfer_files: Vec<String>,
    /// 目标出现外部改动或类型冲突：必须停下进「需要处理」，让用户重新选择。
    pub attention_conflicts: Vec<TargetAnomaly>,
}

/// 单次直传任务内存里的紧凑完成记录表。
#[derive(Debug, Clone, Default)]
pub struct CompletionLedger {
    records: HashMap<String, LedgerRecord>,
    /// 「自己写的版本」：rsync 报过名、这一轮确实变过，但传的时候源在变，内容不能算完成。
    /// 只有目标现在仍是这一版时，才可以不问用户直接重传。与 `records` 互斥。
    own_versions: HashMap<String, FileStamp>,
}

impl CompletionLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn get(&self, rel_path: &str) -> Option<&LedgerRecord> {
        self.records.get(rel_path)
    }

    pub fn remove(&mut self, rel_path: &str) -> Option<LedgerRecord> {
        self.records.remove(rel_path)
    }

    pub fn own_version(&self, rel_path: &str) -> Option<FileStamp> {
        self.own_versions.get(rel_path).copied()
    }

    pub fn record_own_version(&mut self, rel_path: String, target_after: FileStamp) {
        self.records.remove(&rel_path);
        self.own_versions.insert(rel_path, target_after);
    }

    /// 用户重新选过之后，丢掉和他看到的不一致的「自己写的版本」。
    pub fn retain_own_versions(&mut self, mut keep: impl FnMut(&str, FileStamp) -> bool) {
        self.own_versions.retain(|rel, stamp| keep(rel, *stamp));
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.records.keys()
    }

    /// 记录一个已确认完成落盘的文件（`source_before` 必须是传输开始前读到的源快照）。
    pub fn record_completed(
        &mut self,
        rel_path: String,
        source_before: FileStamp,
        target_after: FileStamp,
    ) {
        self.own_versions.remove(&rel_path);
        self.records.insert(
            rel_path,
            LedgerRecord {
                source: source_before,
                target: target_after,
            },
        );
    }

    /// 重试或断线重连前，把当前扫描到的源快照 `current_sources`、当前目标状态 `current_targets`
    /// 与任务初始目标快照 `initial_targets` 及本表逐项比对（覆盖 P2「完成记录」全部四种情况）。
    pub fn reconcile_for_retry(
        &self,
        ordered_source_files: &[String],
        current_sources: &HashMap<String, FileStamp>,
        initial_targets: &HashMap<String, PreTargetRecord>,
        current_targets: &HashMap<String, (EntryKindTag, Option<FileStamp>)>,
        existing_policy: ExistingFilePolicy,
    ) -> RetryReconcilePlan {
        let mut plan = RetryReconcilePlan::default();

        for rel in ordered_source_files {
            let Some(&src_now) = current_sources.get(rel) else {
                continue;
            };
            let dst_now = current_targets.get(rel).copied();

            // 如果当前目标位置变成了非普通文件（目录、符号链接等），一律报类型变化冲突！
            if let Some((kind, _)) = dst_now {
                if kind != EntryKindTag::File {
                    plan.attention_conflicts.push(TargetAnomaly {
                        rel_path: rel.clone(),
                        kind: TargetAnomalyKind::TargetTypeChanged,
                    });
                    continue;
                }
            }

            if let Some(ledger_rec) = self.records.get(rel) {
                match dst_now {
                    Some((EntryKindTag::File, Some(dst_stamp)))
                        if dst_stamp == ledger_rec.target =>
                    {
                        if src_now == ledger_rec.source {
                            // 情况 1：两边都没变 -> 算「已完成」，从列表去掉！
                            plan.completed_files.push((rel.clone(), src_now.size));
                        } else {
                            // 情况 2：源变了（大小、mtime 或 ctime）、目标没变 -> 单独重传（不带 --ignore-existing）！
                            plan.modified_source_retransfers
                                .push((rel.clone(), ledger_rec.target));
                        }
                    }
                    _ => {
                        // 情况 3：目标被别人改过或删掉 -> 不动它，进「需要处理」！
                        plan.attention_conflicts.push(TargetAnomaly {
                            rel_path: rel.clone(),
                            kind: TargetAnomalyKind::CompletedTargetModified,
                        });
                    }
                }
                continue;
            }

            // 目标还是我们上一轮写的那一版（当时源在变）：按「源更新过」单独重传。
            if let Some(own) = self.own_version(rel) {
                if dst_now == Some((EntryKindTag::File, Some(own))) {
                    plan.modified_source_retransfers.push((rel.clone(), own));
                    continue;
                }
            }

            // 情况 4：没有完成记录（上一轮还没传到它，或读不出来）
            match (initial_targets.get(rel), dst_now) {
                // 开始前没有、现在目标也没有 -> 正常待传
                (None, None) => {
                    plan.normal_transfer_files.push(rel.clone());
                }
                // 开始前没有、现在目标上冒出来了 -> 进「需要处理」！
                (None, Some(_)) => {
                    plan.attention_conflicts.push(TargetAnomaly {
                        rel_path: rel.clone(),
                        kind: TargetAnomalyKind::UnexpectedTargetAppeared,
                    });
                }
                // 开始前不是普通文件（比如原来是目录）
                (Some(pre), _) if pre.kind != EntryKindTag::File => {
                    plan.attention_conflicts.push(TargetAnomaly {
                        rel_path: rel.clone(),
                        kind: TargetAnomalyKind::TargetTypeChanged,
                    });
                }
                // 开始前有这个文件，但现在目标文件消失或被别人改过了 -> 进「需要处理」，不沿用旧覆盖！
                (Some(pre), Some((EntryKindTag::File, Some(dst_stamp))))
                    if pre.file_stamp == Some(dst_stamp) =>
                {
                    match existing_policy {
                        ExistingFilePolicy::Overwrite => {
                            plan.normal_transfer_files.push(rel.clone());
                        }
                        ExistingFilePolicy::Skip => {
                            plan.skipped_existing_files
                                .push((rel.clone(), src_now.size));
                        }
                        ExistingFilePolicy::NeedsPrompt => {
                            plan.attention_conflicts.push(TargetAnomaly {
                                rel_path: rel.clone(),
                                kind: TargetAnomalyKind::UnexpectedTargetAppeared,
                            });
                        }
                    }
                }
                (Some(_), _) => {
                    plan.attention_conflicts.push(TargetAnomaly {
                        rel_path: rel.clone(),
                        kind: TargetAnomalyKind::PreExistingTargetModified,
                    });
                }
            }
        }

        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(size: u64, mtime: i64, ctime: i64) -> FileStamp {
        FileStamp {
            size,
            mtime_sec: mtime,
            mtime_nsec: 0,
            ctime_sec: ctime,
            ctime_nsec: 0,
        }
    }

    #[test]
    fn ledger_covers_all_four_retry_cases_including_ctime_change_under_skip_existing() {
        let mut ledger = CompletionLedger::new();
        // a.txt：上一轮已传完，源和目标都没变 -> 情况 1（已完成，不算跳过）
        ledger.record_completed("a.txt".to_owned(), stamp(100, 10, 10), stamp(100, 50, 50));
        // b.txt：上一轮已传完，之后源被改了内容且 mtime 被 touch 改回 10，但 ctime 变成了 99 -> 情况 2（单独重传！）
        ledger.record_completed("b.txt".to_owned(), stamp(200, 10, 10), stamp(200, 50, 50));
        // c.txt：上一轮已传完，但目标被别人改成了 250 字节 -> 情况 3（需要处理）
        ledger.record_completed("c.txt".to_owned(), stamp(300, 10, 10), stamp(300, 50, 50));
        // d.txt：没有记录，开始前就存在且未变，策略是 Skip -> 情况 4a（按原策略跳过）
        // e.txt：没有记录，开始前不存在，现在目标也没有 -> 情况 4b（正常传）
        // f.txt：没有记录，开始前不存在，但断线期间别人新建了同名文件 -> 情况 4c（需要处理）

        let ordered = vec![
            "a.txt".to_owned(),
            "b.txt".to_owned(),
            "c.txt".to_owned(),
            "d.txt".to_owned(),
            "e.txt".to_owned(),
            "f.txt".to_owned(),
        ];
        let mut current_sources = HashMap::new();
        current_sources.insert("a.txt".to_owned(), stamp(100, 10, 10));
        current_sources.insert("b.txt".to_owned(), stamp(200, 10, 99)); // mtime 没变，ctime 变了！
        current_sources.insert("c.txt".to_owned(), stamp(300, 10, 10));
        current_sources.insert("d.txt".to_owned(), stamp(400, 10, 10));
        current_sources.insert("e.txt".to_owned(), stamp(500, 10, 10));
        current_sources.insert("f.txt".to_owned(), stamp(600, 10, 10));

        let mut initial_targets = HashMap::new();
        initial_targets.insert(
            "d.txt".to_owned(),
            PreTargetRecord {
                kind: EntryKindTag::File,
                file_stamp: Some(stamp(400, 5, 5)),
            },
        );

        let mut current_targets = HashMap::new();
        current_targets.insert(
            "a.txt".to_owned(),
            (EntryKindTag::File, Some(stamp(100, 50, 50))),
        );
        current_targets.insert(
            "b.txt".to_owned(),
            (EntryKindTag::File, Some(stamp(200, 50, 50))),
        );
        current_targets.insert(
            "c.txt".to_owned(),
            (EntryKindTag::File, Some(stamp(250, 60, 60))),
        );
        current_targets.insert(
            "d.txt".to_owned(),
            (EntryKindTag::File, Some(stamp(400, 5, 5))),
        );
        current_targets.insert(
            "f.txt".to_owned(),
            (EntryKindTag::File, Some(stamp(999, 70, 70))),
        );

        // 先测无异常冲突时（只选 a, b, d, e）：
        let clean_order = vec![
            "a.txt".to_owned(),
            "b.txt".to_owned(),
            "d.txt".to_owned(),
            "e.txt".to_owned(),
        ];
        let plan_ok = ledger.reconcile_for_retry(
            &clean_order,
            &current_sources,
            &initial_targets,
            &current_targets,
            ExistingFilePolicy::Skip,
        );
        assert!(plan_ok.attention_conflicts.is_empty());
        assert_eq!(plan_ok.completed_files, vec![("a.txt".to_owned(), 100)]);
        assert_eq!(
            plan_ok.modified_source_retransfers,
            vec![("b.txt".to_owned(), stamp(200, 50, 50))]
        );
        assert_eq!(
            plan_ok.skipped_existing_files,
            vec![("d.txt".to_owned(), 400)]
        );
        assert_eq!(plan_ok.normal_transfer_files, vec!["e.txt".to_owned()]);

        // 再测全集（含 c.txt 目标被改、f.txt 新冒出来）：准确报出两条异常变化
        let plan_full = ledger.reconcile_for_retry(
            &ordered,
            &current_sources,
            &initial_targets,
            &current_targets,
            ExistingFilePolicy::Skip,
        );
        assert_eq!(
            plan_full.attention_conflicts,
            vec![
                TargetAnomaly {
                    rel_path: "c.txt".to_owned(),
                    kind: TargetAnomalyKind::CompletedTargetModified,
                },
                TargetAnomaly {
                    rel_path: "f.txt".to_owned(),
                    kind: TargetAnomalyKind::UnexpectedTargetAppeared,
                },
            ]
        );
    }
}
