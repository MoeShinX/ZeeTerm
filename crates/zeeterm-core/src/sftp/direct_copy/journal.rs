//! 本机记录直传临时目录并在下次传同一目录时清理超期残留（P2「续传和临时文件」）。
//!
//! 规则：
//! - 每次在目标服务器建带任务标识的隐藏临时目录前，先在本机落一条记录（任务标识、服务器身份、父目录、临时目录、创建时间）；
//! - 正常完成、取消、改用中转或移除失败记录清完远端目录后，立刻删掉本机记录；
//! - 下次直传到**同一个目标目录**时，只检查本机有记录、超过 7 天没动、目标上不是符号链接、且目标服务器上没有对应 `ZT_TASK` 进程的目录；
//! - 本机没记录的远端隐藏目录一律不碰（可能是另一台电脑上的 ZeeTerm 留着重试的），也绝不主动去扫其他目录。

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::sftp::direct_copy::DirectHost;
use crate::sftp::direct_copy::command::{DIRECT_TEMP_DIR_PREFIX, validate_task_tag};
use crate::sftp::path as remote_path;
use crate::sftp::server_copy::shell_quote;

/// 异常退出残留临时目录的最小静默超期时间：7 天（秒）。
pub const STALE_TEMP_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;

/// 一条本机直传临时目录记录。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JournalRecord {
    pub task_tag: String,
    pub target_server_key: String,
    pub parent_dir: String,
    pub temp_dir: String,
    pub created_unix_secs: u64,
}

/// 线程安全的本机直传临时目录日志表（持久化为 JSON 文件）。
pub struct DirectCopyJournal {
    path: PathBuf,
    lock: Mutex<()>,
}

impl DirectCopyJournal {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_all(&self) -> Vec<JournalRecord> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        read_records(&self.path)
    }

    /// 登记一个新的临时目录记录。
    pub fn record_started(&self, mut record: JournalRecord) -> Result<(), std::io::Error> {
        record.parent_dir = remote_path::normalize(&record.parent_dir);
        record.temp_dir = remote_path::normalize(&record.temp_dir);
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut list = read_records(&self.path);
        list.retain(|r| {
            !(r.task_tag == record.task_tag && r.target_server_key == record.target_server_key)
        });
        list.push(record);
        write_records(&self.path, &list)
    }

    /// 远端临时目录已确认清理（或确认已不存在）后删除本机记录。
    pub fn record_cleaned(
        &self,
        task_tag: &str,
        target_server_key: &str,
    ) -> Result<(), std::io::Error> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut list = read_records(&self.path);
        let before = list.len();
        list.retain(|r| !(r.task_tag == task_tag && r.target_server_key == target_server_key));
        if list.len() != before {
            write_records(&self.path, &list)?;
        }
        Ok(())
    }

    /// 筛选同一台服务器、同一个父目录下本机记录在案且已满 7 天的候选残留项。
    pub fn stale_candidates_for_dir(
        &self,
        target_server_key: &str,
        parent_dir: &str,
        now_unix_secs: u64,
    ) -> Vec<JournalRecord> {
        let norm_parent = remote_path::normalize(parent_dir);
        self.load_all()
            .into_iter()
            .filter(|rec| {
                rec.target_server_key == target_server_key
                    && remote_path::normalize(&rec.parent_dir) == norm_parent
                    && now_unix_secs.saturating_sub(rec.created_unix_secs)
                        >= STALE_TEMP_MAX_AGE_SECS
            })
            .collect()
    }

    /// 下次直传到 `parent_dir` 前，按本机记录顺手清理已超过 7 天没动且无对应进程的自身残留目录。
    ///
    /// 返回本次实际清掉（或确认已不存在而销账）的 `task_tag` 列表。
    pub async fn cleanup_stale_for_dir(
        &self,
        target_host: &dyn DirectHost,
        parent_dir: &str,
        now_unix_secs: u64,
        cancel: &AtomicBool,
    ) -> Vec<String> {
        let candidates =
            self.stale_candidates_for_dir(target_host.server_key(), parent_dir, now_unix_secs);
        let mut cleaned = Vec::new();
        for rec in candidates {
            if validate_task_tag(&rec.task_tag).is_err() {
                continue;
            }
            let base = remote_path::file_name(&rec.temp_dir);
            if !base.starts_with(DIRECT_TEMP_DIR_PREFIX) || !base.contains(&rec.task_tag) {
                continue;
            }
            // 在目标服务器上校验：
            // 1. 若不存在 -> 直接销账；
            // 2. 若是符号链接 -> 绝不跟随、绝不删除；
            // 3. 若 /proc 里仍有 ZT_TASK=<tag> 的进程 -> 不碰；
            // 4. 目录自身或内部任何条目在最近 7 天内动过 -> 不碰；
            // 5. 都满足时才安全删除该隐藏目录。
            let script = format!(
                concat!(
                    "# zt-op: clean-stale-temp\n",
                    "LC_ALL=C\n",
                    "export LC_ALL\n",
                    "d={quoted_dir}\n",
                    "tag={quoted_tag}\n",
                    "if [ -L \"$d\" ]; then printf 'STATUS=SYMLINK\\n'; exit 0; fi\n",
                    "if [ ! -e \"$d\" ]; then printf 'STATUS=GONE\\n'; exit 0; fi\n",
                    "if [ ! -d \"$d\" ]; then printf 'STATUS=NOT_DIR\\n'; exit 0; fi\n",
                    "for envf in /proc/[0-9]*/environ; do\n",
                    "  [ -r \"$envf\" ] || continue\n",
                    "  pid=${{envf#/proc/}}\n",
                    "  pid=${{pid%/environ}}\n",
                    "  [ \"$pid\" = \"$$\" ] && continue\n",
                    "  if tr '\\0' '\\n' <\"$envf\" 2>/dev/null | grep -Fx -- \"ZT_TASK=$tag\" >/dev/null 2>&1; then\n",
                    "    printf 'STATUS=BUSY\\n'; exit 0\n",
                    "  fi\n",
                    "done\n",
                    "recent=$(find \"$d\" -mtime -7 -print -quit 2>/dev/null || printf 'ERR')\n",
                    "if [ -n \"$recent\" ]; then printf 'STATUS=RECENT\\n'; exit 0; fi\n",
                    "rm -rf -- \"$d\" && printf 'STATUS=CLEANED\\n'\n",
                ),
                quoted_dir = shell_quote(&rec.temp_dir),
                quoted_tag = shell_quote(&rec.task_tag),
            );
            if let Ok(cap) = target_host
                .exec_script(&script, Duration::from_secs(10), cancel)
                .await
            {
                if cap.exit_code == Some(0)
                    && (cap.stdout.contains("STATUS=CLEANED")
                        || cap.stdout.contains("STATUS=GONE"))
                {
                    let _ = self.record_cleaned(&rec.task_tag, &rec.target_server_key);
                    cleaned.push(rec.task_tag);
                }
            }
        }
        cleaned
    }
}

fn read_records(path: &Path) -> Vec<JournalRecord> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write_records(path: &Path, records: &[JournalRecord]) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(records)
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
