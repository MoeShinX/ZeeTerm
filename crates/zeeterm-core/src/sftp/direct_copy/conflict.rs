//! P3 顶层同名冲突（文件 3 种 / 目录 4 种选择）、类型冲突拦截、防复制进自身及流式万级文件扫描解析。

use crate::error::{reason_keys as rk, Reason};
use crate::sftp::direct_copy::ledger::{EntryKindTag, FileStamp};
use crate::sftp::direct_copy::session::RemoteTreeEntry;
use crate::sftp::path as remote_path;
use crate::sftp::server_copy::is_same_or_inside;
use crate::sftp::transfer::copy_path;

/// 顶层同名条目是**普通文件**时的三种选择（P3 第 1 条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectFileConflictChoice {
    /// 覆盖：换成源文件（加 `--ignore-times`）。
    Overwrite,
    /// 跳过：不传。
    Skip,
    /// 改名：传成新名字（独占无覆盖落盘，原文件不动）。
    Rename(String),
}

/// 顶层同名条目是**目录**时的四种选择（P3 第 1、3 条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectDirConflictChoice {
    /// 跳过整个目录：该目录完全不参与传输，里面的新文件也不传（直接从列表里去掉，绝不依赖 `--ignore-existing`）。
    SkipDir,
    /// 合并，同名文件跳过：只传目标没有的文件（`--ignore-existing`）。
    MergeSkipExisting,
    /// 合并，同名文件覆盖：同名的换成源文件（`--ignore-times`），目标多出来的文件留着。
    MergeOverwrite,
    /// 改名：传进新的顶层目录（独占 `mkdir` 创建，原目录完全不动）。
    Rename(String),
}

/// 一个顶层同名条目的用户决定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectTopConflictDecision {
    File(DirectFileConflictChoice),
    Dir(DirectDirConflictChoice),
}

/// 开始前检测出的一个顶层同名冲突（供界面冲突面板一次问清）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectTopConflict {
    /// 顶层条目名（相对 `source_root`）。
    pub top_name: String,
    pub is_dir: bool,
    pub source_path: String,
    pub target_path: String,
    pub source_size: Option<u64>,
    pub target_size: Option<u64>,
    pub source_mtime: Option<u32>,
    pub target_mtime: Option<u32>,
    /// 目标目录下第一个未被占用的自动改名建议（相对名，例如 `report - 副本` 或 `report (2)`）。
    pub suggested_new_name: String,
    /// H4.2：目录内文件有变化或新冒出冲突时列出的前几条文件相对路径（最多 4 条）。
    pub changed_files: Vec<String>,
    /// H4.2：该顶层目录下有变化或冲突的文件总数。
    pub changed_total: usize,
}

/// 校验用户在冲突面板里填的新顶层名字（不能是空、`.`、`..`，不能含 `/` 或 `\0`）。
pub fn validate_renamed_top_name(new_name: &str) -> Result<String, Reason> {
    let trimmed = new_name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\0')
    {
        return Err(Reason::new(
            rk::DIRECT_UNSAFE_FILENAME,
            format!("新名字不合法（{new_name}），不能包含 '/' 或为空"),
        )
        .with("detail", "invalid rename target name"));
    }
    Ok(trimmed.to_owned())
}

/// 在目标目录现有顶层名字集合 `existing_names` 里挑第一个没被占用的副本名字。
pub fn suggest_free_top_name(
    original_name: &str,
    existing_names: &std::collections::HashSet<String>,
) -> String {
    let fake_full = remote_path::join("/dst", original_name);
    for idx in 1..=1000 {
        let candidate_full = copy_path(&fake_full, idx);
        let candidate_name = remote_path::file_name(&candidate_full);
        if !existing_names.contains(&candidate_name) {
            return candidate_name;
        }
    }
    remote_path::file_name(&copy_path(&fake_full, 1))
}

/// 类型冲突错误（P3 第 6 条 / H15：源是文件、目标是目录/符号链接，或反过来 -> 直接报错，绝不删用户的任何东西）。
pub fn type_conflict_reason(
    source_path: &str,
    src_kind: EntryKindTag,
    target_path: &str,
    dst_kind: EntryKindTag,
) -> Reason {
    let (src_zh, src_en) = kind_words(src_kind);
    let (dst_zh, dst_en) = kind_words(dst_kind);
    Reason::new(
        rk::DIRECT_TYPE_CONFLICT,
        format!(
            "类型冲突：源 {source_path} 是{src_zh}，而目标 {target_path} 已存在且是{dst_zh}，未改动目标"
        ),
    )
    .with("source", source_path)
    .with("target", target_path)
    .with("src_kind_en", src_en)
    .with("dst_kind_en", dst_en)
}

/// H15：合并子树中存在多处类型冲突时汇总列出冲突路径（单处直接走 [`type_conflict_reason`]）。
pub fn nested_type_conflicts_reason(
    conflicts: &[(String, EntryKindTag, String, EntryKindTag)],
) -> Reason {
    if let [(src_p, src_k, dst_p, dst_k)] = conflicts {
        return type_conflict_reason(src_p, *src_k, dst_p, *dst_k);
    }
    let total = conflicts.len();
    let shown_zh: Vec<String> = conflicts
        .iter()
        .take(4)
        .map(|(_, sk, dp, dk)| {
            let (s_zh, _) = kind_words(*sk);
            let (d_zh, _) = kind_words(*dk);
            format!("{dp}（源是{s_zh}，目标是{d_zh}）")
        })
        .collect();
    let shown_en: Vec<String> = conflicts
        .iter()
        .take(4)
        .map(|(_, sk, dp, dk)| {
            let (_, s_en) = kind_words(*sk);
            let (_, d_en) = kind_words(*dk);
            format!("{dp} (source {s_en} vs target {d_en})")
        })
        .collect();
    let suffix_zh = if total > 4 {
        format!(" 等共 {total} 处")
    } else {
        String::new()
    };
    let paths_en = if total > 4 {
        format!("{}, ... ({total} total)", shown_en.join(", "))
    } else {
        shown_en.join(", ")
    };
    Reason::new(
        rk::DIRECT_NESTED_TYPE_CONFLICTS,
        format!(
            "类型冲突：发现 {total} 处源与目标类型不一致（{}{}），未改动目标",
            shown_zh.join("；"),
            suffix_zh
        ),
    )
    .with("count", total)
    .with("paths", paths_en)
}

fn kind_words(kind: EntryKindTag) -> (&'static str, &'static str) {
    match kind {
        EntryKindTag::File => ("文件", "file"),
        EntryKindTag::Dir => ("文件夹", "directory"),
        EntryKindTag::Symlink => ("符号链接", "symbolic link"),
        EntryKindTag::Special => ("特殊文件", "special file"),
    }
}

/// P3 第 7 条：防止把文件夹复制进它自己或它的子文件夹里（含同机或共享存储下的真实路径比较）。
pub fn ensure_direct_not_into_self(
    same_machine_or_fs: bool,
    source_dir_real: &str,
    target_dest_real: &str,
) -> Result<(), Reason> {
    if same_machine_or_fs && is_same_or_inside(source_dir_real, target_dest_real) {
        return Err(
            Reason::new(
                rk::SFTP_COPY_INTO_SELF,
                format!(
                    "不能把文件夹 {source_dir_real} 复制到它自己或它的子文件夹里（目标实际位置是 {target_dest_real}）"
                ),
            )
            .with("source", source_dir_real)
            .with("real_target", target_dest_real),
        );
    }
    Ok(())
}

/// 后台扫描 / 收尾核对的阶段进度（P3 第 9 条：上万个文件时分批回报进度、随时可取消）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectScanStage {
    PreparingSource,
    PreparingTarget,
    VerifyingTarget,
    VerifyingSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectScanProgress {
    pub stage: DirectScanStage,
    pub entries_scanned: u64,
}

/// 流式解析 `find -printf 'K\0path\0size\0mtime\0ctime\0'` 的增量状态机。
///
/// 无论目录里有 1 万个还是 10 万个文件，每个 chunk 到达时边收边吐出 [`RemoteTreeEntry`]，
/// 不受单次 `exec_script` 64 KiB 缓冲限制，也不在内存里存第二份原始大字符串。
#[derive(Default)]
pub struct NulScanStreamParser {
    current_field: Vec<u8>,
    fields: Vec<String>,
}

impl NulScanStreamParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_chunk(&mut self, chunk: &[u8]) -> Vec<RemoteTreeEntry> {
        let mut out = Vec::new();
        for &b in chunk {
            if b == 0 {
                let text = String::from_utf8_lossy(&self.current_field).into_owned();
                self.current_field.clear();
                self.fields.push(text);
                if self.fields.len() == 5 {
                    if let Some(entry) = build_entry_from_five(&self.fields) {
                        out.push(entry);
                    }
                    self.fields.clear();
                }
            } else {
                self.current_field.push(b);
            }
        }
        out
    }
}

fn build_entry_from_five(fields: &[String]) -> Option<RemoteTreeEntry> {
    let kind_code = fields[0].trim_matches(|c| c == '\n' || c == '\r');
    if kind_code.is_empty() {
        return None;
    }
    let rel = fields[1].trim_start_matches("./").to_owned();
    if rel.is_empty() {
        return None;
    }
    let size: u64 = fields[2].trim().parse().unwrap_or(0);
    let mtime_sec: i64 = fields[3].trim().parse().unwrap_or(0);
    let ctime_sec: i64 = fields[4].trim().parse().unwrap_or(0);
    let kind = match kind_code {
        "F" => EntryKindTag::File,
        "D" => EntryKindTag::Dir,
        "L" => EntryKindTag::Symlink,
        _ => EntryKindTag::Special,
    };
    let stamp = (kind == EntryKindTag::File).then_some(FileStamp {
        size,
        mtime_sec,
        mtime_nsec: 0,
        ctime_sec,
        ctime_nsec: 0,
    });
    Some(RemoteTreeEntry {
        rel_path: rel,
        kind,
        stamp,
    })
}

/// 生成收尾核对完成摘要（P3 第 8 条：只写核对过数量和大小，**绝不写「内容已校验」**）。
pub fn verified_count_and_size_summary(files: u64, bytes: u64) -> Reason {
    Reason::new(
        rk::DIRECT_VERIFY_COUNT_SIZE_SUMMARY,
        format!("已核对文件数量（{files}）与总大小（{bytes} 字节）"),
    )
    .with("files", files)
    .with("bytes", bytes)
}
