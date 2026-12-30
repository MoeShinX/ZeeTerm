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
    /// `target_path` 是改名后的位置，不是源条目的原名：这时不能选覆盖 / 合并，
    /// 因为那两项作用在原名上，而用户看到的不是原名位置。
    pub renamed_target: bool,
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

/// 流式解析 `find -printf 'K\0path\0size\0mtime\0ctime\0mode\0'` 的增量状态机（H8 / H10）。
///
/// - 严格校验原始 UTF-8 字节，发现非 UTF-8 文件名立即记错拒绝（绝不用 `` 静默替换后照常传输，H8.5）；
/// - 大小、带小数秒的时间（`%T@` / `%C@` -> `*_nsec`，H8.4）、八进制权限（`%m` -> `mode`，H10）任何一项解析失败均报错（H8.6）；
/// - 流结束时调用 [`Self::finish`] 检查尾部是否残留半截记录（H8.6）。
#[derive(Default)]
pub struct NulScanStreamParser {
    current_field: Vec<u8>,
    fields: Vec<Vec<u8>>,
    error: Option<Reason>,
}

impl NulScanStreamParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_chunk(&mut self, chunk: &[u8]) -> Vec<RemoteTreeEntry> {
        if self.error.is_some() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for &b in chunk {
            if b == 0 {
                let field = std::mem::take(&mut self.current_field);
                self.fields.push(field);
                if self.fields.len() == 6 {
                    let raw_fields = std::mem::take(&mut self.fields);
                    match build_entry_from_six(&raw_fields) {
                        Ok(entry) => out.push(entry),
                        Err(err) => {
                            self.error = Some(err);
                            break;
                        }
                    }
                }
            } else {
                self.current_field.push(b);
            }
        }
        out
    }

    pub fn finish(&mut self, host_label: &str) -> Result<(), Reason> {
        if let Some(err) = self.error.take() {
            return Err(err);
        }
        if !self.current_field.is_empty() || !self.fields.is_empty() {
            self.current_field.clear();
            self.fields.clear();
            return Err(Reason::new(
                rk::DIRECT_EXEC_FAILED,
                format!("在 {host_label} 上读取文件列表失败：扫描输出在结尾处不完整"),
            )
            .with("host", host_label)
            .with("detail", "truncated scan record at end of stream"));
        }
        Ok(())
    }
}

fn bad_scan_field(detail_zh: impl Into<String>, detail_en: &'static str) -> Reason {
    let zh = detail_zh.into();
    Reason::new(
        rk::DIRECT_EXEC_FAILED,
        format!("读取远端文件列表失败：{zh}"),
    )
    .with("host", "remote")
    .with("detail", detail_en)
}

fn build_entry_from_six(fields: &[Vec<u8>]) -> Result<RemoteTreeEntry, Reason> {
    let kind_raw = std::str::from_utf8(&fields[0])
        .map_err(|_| bad_scan_field("条目类型非 UTF-8", "non-UTF-8 entry kind"))?;
    let kind_code = kind_raw.trim_matches(|c| c == '\n' || c == '\r');
    let kind = match kind_code {
        "F" => EntryKindTag::File,
        "D" => EntryKindTag::Dir,
        "L" => EntryKindTag::Symlink,
        "S" => EntryKindTag::Special,
        other => {
            return Err(bad_scan_field(
                format!("未知的条目类型标识 {other:?}"),
                "unknown scan entry kind",
            ));
        }
    };

    let path_str = match std::str::from_utf8(&fields[1]) {
        Ok(s) => s,
        Err(_) => {
            let lossy = String::from_utf8_lossy(&fields[1]);
            let preview = lossy.strip_prefix("./").unwrap_or(&lossy).to_owned();
            return Err(Reason::new(
                rk::DIRECT_UNSAFE_FILENAME,
                format!("文件名或路径包含非 UTF-8 字节（{preview}），已拒绝开始传输"),
            )
            .with("detail", format!("non-UTF-8 file name: {preview}")));
        }
    };
    let rel = path_str.strip_prefix("./").unwrap_or(path_str);
    if rel.is_empty() || rel == "." {
        return Err(bad_scan_field(
            "扫描到空的相对路径",
            "empty relative path in scan",
        ));
    }

    let size_str = std::str::from_utf8(&fields[2])
        .map_err(|_| bad_scan_field("文件大小非 UTF-8", "non-UTF-8 file size"))?;
    let size: u64 = size_str.trim().parse().map_err(|_| {
        bad_scan_field(
            format!("无法解析 {rel} 的文件大小 {size_str:?}"),
            "unparseable file size in scan",
        )
    })?;

    let mtime_str = std::str::from_utf8(&fields[3])
        .map_err(|_| bad_scan_field("修改时间非 UTF-8", "non-UTF-8 mtime"))?;
    let (mtime_sec, mtime_nsec) = crate::sftp::direct_copy::ops::parse_sec_nsec(mtime_str)
        .ok_or_else(|| {
            bad_scan_field(
                format!("无法解析 {rel} 的修改时间 {mtime_str:?}"),
                "unparseable mtime in scan",
            )
        })?;

    let ctime_str = std::str::from_utf8(&fields[4])
        .map_err(|_| bad_scan_field("状态时间非 UTF-8", "non-UTF-8 ctime"))?;
    let (ctime_sec, ctime_nsec) = crate::sftp::direct_copy::ops::parse_sec_nsec(ctime_str)
        .ok_or_else(|| {
            bad_scan_field(
                format!("无法解析 {rel} 的状态时间 {ctime_str:?}"),
                "unparseable ctime in scan",
            )
        })?;

    let mode_str = std::str::from_utf8(&fields[5])
        .map_err(|_| bad_scan_field("权限字段非 UTF-8", "non-UTF-8 mode"))?;
    let raw_mode = u32::from_str_radix(mode_str.trim(), 8).map_err(|_| {
        bad_scan_field(
            format!("无法解析 {rel} 的八进制权限 {mode_str:?}"),
            "unparseable octal mode in scan",
        )
    })?;
    let mode = matches!(kind, EntryKindTag::File | EntryKindTag::Dir).then_some(raw_mode);

    let stamp = (kind == EntryKindTag::File).then_some(FileStamp {
        size,
        mtime_sec,
        mtime_nsec,
        ctime_sec,
        ctime_nsec,
    });
    Ok(RemoteTreeEntry {
        rel_path: rel.to_owned(),
        kind,
        stamp,
        mode,
    })
}

/// 与 SFTP 列表/属性一致的人类可读字节数写法（H13.6：不到 1 KB 写 `B`，其余一位小数、100 以上取整，例如 `48_234_496` -> `46.0 MB`）。
pub fn format_human_bytes(size: u64) -> String {
    if size < 1024 {
        return format!("{size} B");
    }
    let mut value = size as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    if value >= 100.0 {
        format!("{} {unit}", value.round() as u64)
    } else {
        format!("{value:.1} {unit}")
    }
}

/// 生成收尾核对完成摘要（P3 第 8 条 & H13.6：只写核对过数量和人类可读总大小，**绝不写「内容已校验」**）。
pub fn verified_count_and_size_summary(files: u64, bytes: u64) -> Reason {
    let size = format_human_bytes(bytes);
    Reason::new(
        rk::DIRECT_VERIFY_COUNT_SIZE_SUMMARY,
        format!("已核对文件数量（{files}）与总大小（{size}）"),
    )
    .with("files", files)
    .with("size", size)
}
