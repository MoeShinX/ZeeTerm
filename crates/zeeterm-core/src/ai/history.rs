//! AI 面板的历史会话（R11）：关掉面板、重启 ZeeTerm 之后还能回看和续接。
//!
//! 存在 `<数据目录>\ai-history\<智能体>\<会话 id>.json`，一个会话一个文件。没有单独的
//! 索引文件：索引和会话文件两处写，任何一处写坏都会对不上；启动 / 打开列表时扫一遍
//! 目录（每种智能体最多 50 个文件）足够快，也不会有"索引说有、文件没了"的情况。
//!
//! 存什么、不存什么：
//! - 存：标题（首条用户消息前 40 字）、创建 / 更新时间、目标主机的**显示名**、用户消息、
//!   AI 回复、工具调用名和参数摘要（每个字符串字段最多 2 KB）、执行结果摘要（每条最多
//!   4 KB）、智能体自己的会话标识（续接用）；
//! - 不存：密码、令牌、能力密钥、桥端口、主机地址 / 用户名。工具参数里名字像凭据的键
//!   整个去掉；调用方把这个对话的能力密钥和连接令牌传进来，正文里出现的一律替换掉
//!   （模型偶尔会把系统提示里的密钥复述出来）。
//!
//! 上限：每种智能体最多保留最近 50 个会话（超出删最旧的）；单个文件最多 2 MB（超出先
//! 丢最早的消息）。写文件先写临时文件再改名，写到一半断电不会留下半个文件；读到坏
//! 文件跳过并记日志，不让整个列表打不开。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::agent::usage::ContextUsage;

/// 每种智能体最多保留的会话数。
pub const MAX_SESSIONS_PER_AGENT: usize = 50;
/// 单个会话文件的上限。
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
/// 每条工具执行结果最多保留的字节数。
pub const MAX_TOOL_OUTPUT_BYTES: usize = 4 * 1024;
/// 工具参数里每个字符串字段最多保留的字节数（参数摘要）。
pub const MAX_TOOL_INPUT_FIELD_BYTES: usize = 2 * 1024;
/// 标题取首条用户消息的前多少个字。
pub const TITLE_CHARS: usize = 40;
/// 主机显示名的上限（防止异常长的名字撑大列表）。
const HOST_LABEL_CHARS: usize = 100;
/// 认得的智能体（目录名就是它们，别的一律拒绝，防止拼出奇怪的路径）。
pub const AGENTS: [&str; 4] = ["opencode", "codex", "claude", "builtin"];
/// 对话记录文件的后缀（内置助手，见 [`HistoryStore::transcript_save`]）。
const TRANSCRIPT_SUFFIX: &str = ".transcript.json";
/// 对话记录文件的上限（超过的由写的一方先丢最早的回合）。
pub const MAX_TRANSCRIPT_BYTES: usize = 8 * 1024 * 1024;
/// 文件格式版本。
const FORMAT_VERSION: u32 = 1;
/// 被截断的内容末尾加的标记。
const TRUNCATED_MARK: &str = "…（已截断）";
/// 正文里出现的密钥替换成这个。
const REDACTED: &str = "[已隐藏]";
/// 工具参数里名字含这些词的键整个去掉（不区分大小写）。
const SECRET_KEY_WORDS: [&str; 9] = [
    "capability",
    "token",
    "password",
    "passphrase",
    "secret",
    "api_key",
    "apikey",
    "authorization",
    "credential",
];

/// 一条消息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryMessage {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    Tool {
        tool: String,
        /// 参数摘要（凭据类的键已去掉、长字符串已截断）。
        #[serde(default)]
        input: Value,
        /// 执行结果摘要（最多 4 KB）。
        #[serde(default)]
        output: String,
        /// 卡片状态（done / error / rejected / stopped / running）。
        #[serde(default)]
        status: String,
    },
}

/// 对话锚定的目标（V2-U15）：第一条消息发出时定下来的那台主机。只存主机库里的 id 和显示名，
/// 不存地址 / 用户名；快速连接（没有主机记录）的终端 `host_id` 为空，名字是个中性的占位。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryAnchor {
    #[serde(default)]
    pub host_id: Option<i64>,
    pub name: String,
}

impl HistoryAnchor {
    /// 名字截到上限（防止异常长的名字撑大列表），空名字当没有锚定。
    fn cleaned(self) -> Option<Self> {
        let name: String = self.name.trim().chars().take(HOST_LABEL_CHARS).collect();
        (!name.is_empty()).then_some(Self { name, ..self })
    }
}

/// 一个会话文件的完整内容。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub version: u32,
    pub id: String,
    pub agent: String,
    pub title: String,
    /// 毫秒时间戳。
    pub created_at: u64,
    pub updated_at: u64,
    /// 目标主机的显示名（主机库里的名字；不是地址）。
    #[serde(default)]
    pub host_label: Option<String>,
    /// 对话锚定的主机；旧文件没有这个字段，按"没有锚定"处理。
    #[serde(default)]
    pub anchor: Option<HistoryAnchor>,
    /// 这个对话最后一次的上下文用量（V2-U15）；旧文件没有，切到这条历史时指示器显示「—」。
    #[serde(default)]
    pub usage: Option<ContextUsage>,
    /// 智能体自己的会话标识（opencode 的 session id、codex 的 thread id、Claude Code
    /// 的 session id），续接用；没有就只能回看。
    #[serde(default)]
    pub agent_session_id: Option<String>,
    #[serde(default)]
    pub messages: Vec<HistoryMessage>,
}

/// 列表里的一项（不带消息正文）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistorySummary {
    pub id: String,
    pub agent: String,
    pub title: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub host_label: Option<String>,
    pub anchor: Option<HistoryAnchor>,
    pub message_count: usize,
    /// 有智能体的会话标识（可以尝试续接）。
    pub resumable: bool,
}

/// 前端交来的一次保存（时间、标题、会话标识由这里定）。
#[derive(Debug, Clone, Deserialize)]
pub struct HistoryDraft {
    pub id: String,
    #[serde(default)]
    pub host_label: Option<String>,
    #[serde(default)]
    pub anchor: Option<HistoryAnchor>,
    #[serde(default)]
    pub usage: Option<ContextUsage>,
    #[serde(default)]
    pub messages: Vec<HistoryMessage>,
}

/// 列表扫描时只解析摘要需要的字段（消息不展开，省内存）。
#[derive(Deserialize)]
struct SummaryOnly {
    id: String,
    agent: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    created_at: u64,
    #[serde(default)]
    updated_at: u64,
    #[serde(default)]
    host_label: Option<String>,
    #[serde(default)]
    anchor: Option<HistoryAnchor>,
    #[serde(default)]
    agent_session_id: Option<String>,
    #[serde(default)]
    messages: Vec<serde::de::IgnoredAny>,
}

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("不认识的智能体：{0}")]
    InvalidAgent(String),
    #[error("会话 id 不合法")]
    InvalidId,
    #[error("历史会话不存在")]
    NotFound,
    #[error("这条历史会话已被删除")]
    Deleted,
    #[error("历史会话文件损坏：{0}")]
    Corrupt(String),
    #[error("读写历史会话失败：{0}")]
    Io(String),
}

#[derive(Default)]
struct CoordState {
    clear_epoch: u64,
    next_seq: u64,
    deleted_ids: HashSet<(String, String)>,
    deleted_sessions: HashSet<(String, String)>,
    latest_seq: HashMap<(String, String), u64>,
    id_locks: HashMap<(String, String), Arc<Mutex<()>>>,
    transcript_locks: HashMap<(String, String), Arc<Mutex<()>>>,
}

/// 同一进程里按历史目录共享的协调器：保证同一条历史按顺序写入、已删除或已清空的记录不会被迟到的保存写回。
///
/// 锁序固定为 `clear_lock` → `id_lock` → `transcript_lock` → `state`，不会死锁。
struct StoreCoord {
    clear_lock: RwLock<()>,
    state: Mutex<CoordState>,
}

impl StoreCoord {
    fn new() -> Self {
        Self {
            clear_lock: RwLock::new(()),
            state: Mutex::new(CoordState::default()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CoordState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn id_lock(&self, agent: &str, id: &str) -> Arc<Mutex<()>> {
        let mut state = self.lock_state();
        state
            .id_locks
            .entry((agent.to_string(), id.to_string()))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn transcript_lock(&self, agent: &str, session_id: &str) -> Arc<Mutex<()>> {
        let mut state = self.lock_state();
        state
            .transcript_locks
            .entry((agent.to_string(), session_id.to_string()))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}

fn store_coord(root: &Path) -> Arc<StoreCoord> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<StoreCoord>>>> = OnceLock::new();
    let map = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(root.to_path_buf())
        .or_insert_with(|| Arc::new(StoreCoord::new()))
        .clone()
}

/// 历史会话的存取。
pub struct HistoryStore {
    root: PathBuf,
}

impl HistoryStore {
    /// `data_dir` 是应用数据目录（支持 `ZEETERM_DATA_DIR` 覆盖，由调用方解析好）。
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("ai-history"),
        }
    }

    /// 历史目录（`<数据目录>\ai-history`）。
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn coord(&self) -> Arc<StoreCoord> {
        store_coord(&self.root)
    }

    /// 当前清空代次：每次「清空历史」递增，用于识别并拦住清空前发起的保存与对话记录写入。
    pub fn current_clear_epoch(&self) -> u64 {
        self.coord().lock_state().clear_epoch
    }

    /// 分配一个单调递增的保存序号（界面线程同步分配，后台按序保存，旧的不能盖掉新的）。
    pub fn next_save_seq(&self) -> u64 {
        let coord = self.coord();
        let mut state = coord.lock_state();
        state.next_seq = state.next_seq.saturating_add(1);
        state.next_seq
    }

    /// 进程内是否已标记删除这条历史。
    pub fn is_deleted(&self, agent: &str, id: &str) -> bool {
        let coord = self.coord();
        let state = coord.lock_state();
        state
            .deleted_ids
            .contains(&(agent.to_string(), id.to_string()))
    }

    /// 立刻在进程内把某条历史（及已知的智能体会话标识）标记为已删除，阻止在途或后续保存再写回。
    pub fn mark_deleted(&self, agent: &str, id: &str, session_id: Option<&str>) {
        let coord = self.coord();
        let mut state = coord.lock_state();
        state
            .deleted_ids
            .insert((agent.to_string(), id.to_string()));
        if let Some(sid) = session_id {
            if valid_agent_session_id(sid) {
                state
                    .deleted_sessions
                    .insert((agent.to_string(), sid.to_string()));
            }
        }
    }

    /// 开始一次清空历史：立刻递增清空代次，让此前在途的保存和内置助手记录写入立刻失效。
    pub fn begin_clear(&self) -> u64 {
        let coord = self.coord();
        let mut state = coord.lock_state();
        state.clear_epoch = state.clear_epoch.saturating_add(1);
        state.clear_epoch
    }

    fn agent_dir(&self, agent: &str) -> Result<PathBuf, HistoryError> {
        if !AGENTS.contains(&agent) {
            return Err(HistoryError::InvalidAgent(agent.to_string()));
        }
        Ok(self.root.join(agent))
    }

    fn file_of(&self, agent: &str, id: &str) -> Result<PathBuf, HistoryError> {
        if !valid_id(id) {
            return Err(HistoryError::InvalidId);
        }
        Ok(self.agent_dir(agent)?.join(format!("{id}.json")))
    }

    /// 保存（新建或覆盖）一个会话。没有任何用户消息时不存，返回 `Ok(None)`。
    ///
    /// `agent_session_id` 是这次拿到的智能体会话标识；None 时沿用文件里原来的。
    /// `secrets` 是要从正文里抹掉的字符串（这个对话的能力密钥、连接令牌）。
    pub fn save(
        &self,
        agent: &str,
        draft: HistoryDraft,
        agent_session_id: Option<String>,
        secrets: &[&str],
        now_ms: u64,
    ) -> Result<Option<HistorySummary>, HistoryError> {
        let seq = self.next_save_seq();
        let epoch = self.current_clear_epoch();
        self.save_ordered(agent, draft, agent_session_id, secrets, now_ms, seq, epoch)
    }

    /// 按调用方分配的序号与清空代次保存一个会话：
    /// - 同一条历史互斥串行写入；
    /// - 已被删除或早于当前清空代次的保存返回 `Err(HistoryError::Deleted)`，绝不写回；
    /// - 序号早于已落盘最新版本的旧保存直接跳过，返回 `Ok(None)`，不能盖掉新内容。
    #[allow(clippy::too_many_arguments)]
    pub fn save_ordered(
        &self,
        agent: &str,
        draft: HistoryDraft,
        agent_session_id: Option<String>,
        secrets: &[&str],
        now_ms: u64,
        seq: u64,
        created_clear_epoch: u64,
    ) -> Result<Option<HistorySummary>, HistoryError> {
        let path = self.file_of(agent, &draft.id)?;
        let coord = self.coord();
        let _clear_guard = coord
            .clear_lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id_lock = coord.id_lock(agent, &draft.id);
        let _id_guard = id_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let key = (agent.to_string(), draft.id.clone());
        {
            let state = coord.lock_state();
            if state.clear_epoch > created_clear_epoch || state.deleted_ids.contains(&key) {
                return Err(HistoryError::Deleted);
            }
            if let Some(&last) = state.latest_seq.get(&key) {
                if seq < last {
                    return Ok(None);
                }
            }
        }

        let messages: Vec<HistoryMessage> = draft
            .messages
            .into_iter()
            .map(|m| sanitize_message(m, secrets))
            .collect();
        let Some(title) = title_of(&messages) else {
            return Ok(None);
        };
        // 原来的文件读不出来（坏了）就当新的：创建时间从现在算，不因为坏文件存不了。
        let previous = read_record(&path).ok();
        let record = HistoryRecord {
            version: FORMAT_VERSION,
            id: draft.id,
            agent: agent.to_string(),
            title,
            created_at: previous.as_ref().map_or(now_ms, |p| p.created_at),
            updated_at: now_ms,
            host_label: draft
                .host_label
                .map(|h| h.trim().chars().take(HOST_LABEL_CHARS).collect::<String>())
                .filter(|h| !h.is_empty()),
            anchor: draft.anchor.and_then(HistoryAnchor::cleaned),
            usage: draft.usage,
            agent_session_id: agent_session_id
                .filter(|s| !s.trim().is_empty())
                .or_else(|| previous.and_then(|p| p.agent_session_id)),
            messages,
        };
        let (bytes, message_count) = encode_within_limit(record.clone())?;
        let dir = self.agent_dir(agent)?;
        std::fs::create_dir_all(&dir).map_err(|e| HistoryError::Io(e.to_string()))?;

        // 真正写盘前再确认一次有没有在刚过去的空档里被删除或清空。
        {
            let state = coord.lock_state();
            if state.clear_epoch > created_clear_epoch || state.deleted_ids.contains(&key) {
                return Err(HistoryError::Deleted);
            }
        }
        write_atomically(&dir, &path, &bytes)?;
        {
            let mut state = coord.lock_state();
            if state.clear_epoch > created_clear_epoch || state.deleted_ids.contains(&key) {
                drop(state);
                let _ = std::fs::remove_file(&path);
                return Err(HistoryError::Deleted);
            }
            state.latest_seq.insert(key, seq);
        }
        self.prune(&dir, &path);
        Ok(Some(HistorySummary {
            id: record.id,
            agent: record.agent,
            title: record.title,
            created_at: record.created_at,
            updated_at: record.updated_at,
            host_label: record.host_label,
            anchor: record.anchor,
            message_count,
            resumable: record.agent_session_id.is_some(),
        }))
    }

    /// 某个智能体的历史列表，按更新时间从新到旧。坏文件跳过并记日志。
    pub fn list(&self, agent: &str) -> Result<Vec<HistorySummary>, HistoryError> {
        let dir = self.agent_dir(agent)?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(HistoryError::Io(err.to_string())),
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(id) = history_file_id(&path) else {
                continue;
            };
            match read_summary(&path) {
                Ok(summary) if summary.id == id && summary.agent == agent => out.push(summary),
                Ok(_) => {
                    tracing::warn!(file = %id, "历史会话文件的 id / 智能体和文件名对不上，跳过")
                }
                Err(err) => tracing::warn!(file = %id, error = %err, "历史会话文件读不了，跳过"),
            }
        }
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.id.cmp(&a.id)));
        Ok(out)
    }

    /// 读一个会话（回看 / 续接）。
    pub fn load(&self, agent: &str, id: &str) -> Result<HistoryRecord, HistoryError> {
        let path = self.file_of(agent, id)?;
        let mut record = read_record(&path)?;
        if record.agent != agent || record.id != id {
            return Err(HistoryError::Corrupt(
                "id / 智能体和文件名对不上".to_string(),
            ));
        }
        // 续接时这个标识会拼进智能体的命令行参数（例如 claude --resume）：样子不对就当没有，
        // 按"上下文没带过去"的新会话继续。
        if record
            .agent_session_id
            .as_deref()
            .is_some_and(|session| !valid_agent_session_id(session))
        {
            tracing::warn!(agent, "历史会话里的智能体会话标识格式不对，按新会话处理");
            record.agent_session_id = None;
        }
        Ok(record)
    }

    /// 删一个会话（不存在也算成功），并在进程内标记已删除，防止排队保存或内置助手完整记录写回。
    pub fn delete(&self, agent: &str, id: &str) -> Result<(), HistoryError> {
        self.delete_with_session(agent, id, None)
    }

    /// 删一个会话并同时屏蔽已知的智能体会话完整记录（例如当前正在用的对话尚未把 session_id 写入历史文件时）。
    pub fn delete_with_session(
        &self,
        agent: &str,
        id: &str,
        known_session_id: Option<&str>,
    ) -> Result<(), HistoryError> {
        let path = self.file_of(agent, id)?;
        self.mark_deleted(agent, id, known_session_id);
        let coord = self.coord();
        let _clear_guard = coord
            .clear_lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id_lock = coord.id_lock(agent, id);
        let _id_guard = id_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 内置助手的完整对话记录（含思考块签名）和这条历史一起走，同时登记到已删会话集合。
        self.drop_transcript_of(&path);
        if let Some(sid) = known_session_id {
            if valid_agent_session_id(sid) {
                let t_lock = coord.transcript_lock(agent, sid);
                let _t_guard = t_lock
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let _ = self.transcript_delete_unlocked(agent, sid);
            }
        }
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(HistoryError::Io(err.to_string())),
        }
    }

    /// 清空所有智能体的历史，返回删掉了几个会话。只删我们自己的文件，目录里别的东西不碰。
    pub fn clear(&self) -> Result<usize, HistoryError> {
        self.begin_clear();
        self.finish_clear()
    }

    /// 在调用方已先调用 [`Self::begin_clear`] 之后执行实际磁盘清理（拿写锁等完所有在途写入后再删）。
    pub fn finish_clear(&self) -> Result<usize, HistoryError> {
        let coord = self.coord();
        let _clear_guard = coord
            .clear_lock
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut removed = 0;
        for agent in AGENTS {
            let dir = self.root.join(agent);
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(HistoryError::Io(err.to_string())),
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let transcript = is_transcript_file(&path);
                let hist_id = history_file_id(&path);
                let ours = hist_id.is_some() || is_temp_file(&path) || transcript;
                if let Some(id) = hist_id {
                    let mut state = coord.lock_state();
                    state.deleted_ids.insert((agent.to_string(), id));
                } else if transcript {
                    if let Some(sid) = transcript_session_id(&path) {
                        let mut state = coord.lock_state();
                        state.deleted_sessions.insert((agent.to_string(), sid));
                    }
                }
                if ours
                    && std::fs::remove_file(&path).is_ok()
                    && !is_temp_file(&path)
                    && !transcript
                {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// 保存智能体自己的完整对话记录（内置助手：含思考块签名、工具调用与结果，续接时原样
    /// 载回）。和历史会话文件并排存，文件名 `<智能体会话标识>.transcript.json`；`list` 不认它
    /// （名字里有点），`delete` / `clear` / 超出上限的清理会带上它。
    pub fn transcript_save(
        &self,
        agent: &str,
        session_id: &str,
        bytes: &[u8],
    ) -> Result<(), HistoryError> {
        let epoch = self.current_clear_epoch();
        self.transcript_save_guarded(agent, session_id, bytes, epoch)
    }

    /// 带清空代次与已删除会话检查的完整对话记录保存：对应历史被删或历史已清空时拒绝写回。
    pub fn transcript_save_guarded(
        &self,
        agent: &str,
        session_id: &str,
        bytes: &[u8],
        created_clear_epoch: u64,
    ) -> Result<(), HistoryError> {
        let path = self.transcript_file_of(agent, session_id)?;
        let coord = self.coord();
        let _clear_guard = coord
            .clear_lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let t_lock = coord.transcript_lock(agent, session_id);
        let _t_guard = t_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = (agent.to_string(), session_id.to_string());
        {
            let state = coord.lock_state();
            if state.clear_epoch > created_clear_epoch || state.deleted_sessions.contains(&key) {
                return Err(HistoryError::Deleted);
            }
        }
        let dir = self.agent_dir(agent)?;
        std::fs::create_dir_all(&dir).map_err(|e| HistoryError::Io(e.to_string()))?;
        write_atomically(&dir, &path, bytes)
    }

    /// 读 [`HistoryStore::transcript_save`] 存的记录；没有就是 `None`。
    pub fn transcript_load(
        &self,
        agent: &str,
        session_id: &str,
    ) -> Result<Option<Vec<u8>>, HistoryError> {
        let path = self.transcript_file_of(agent, session_id)?;
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(HistoryError::Io(err.to_string())),
        };
        if meta.len() > MAX_TRANSCRIPT_BYTES as u64 * 2 {
            return Err(HistoryError::Corrupt("对话记录超过上限".to_string()));
        }
        std::fs::read(&path)
            .map(Some)
            .map_err(|e| HistoryError::Io(e.to_string()))
    }

    /// 删对话记录（不存在也算成功）。
    pub fn transcript_delete(&self, agent: &str, session_id: &str) -> Result<(), HistoryError> {
        let coord = self.coord();
        let _clear_guard = coord
            .clear_lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let t_lock = coord.transcript_lock(agent, session_id);
        let _t_guard = t_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.transcript_delete_unlocked(agent, session_id)
    }

    fn transcript_delete_unlocked(
        &self,
        agent: &str,
        session_id: &str,
    ) -> Result<(), HistoryError> {
        let path = self.transcript_file_of(agent, session_id)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(HistoryError::Io(err.to_string())),
        }
    }

    fn transcript_file_of(&self, agent: &str, session_id: &str) -> Result<PathBuf, HistoryError> {
        if !valid_agent_session_id(session_id) {
            return Err(HistoryError::InvalidId);
        }
        Ok(self
            .agent_dir(agent)?
            .join(format!("{session_id}{TRANSCRIPT_SUFFIX}")))
    }

    /// 历史会话文件对应的对话记录一起删（读不出来就算了）。调用方已持有 `clear_lock.read()`。
    fn drop_transcript_of(&self, history_file: &Path) {
        let Ok(record) = read_record(history_file) else {
            return;
        };
        let Some(session) = record
            .agent_session_id
            .filter(|s| valid_agent_session_id(s))
        else {
            return;
        };
        let coord = self.coord();
        {
            let mut state = coord.lock_state();
            state
                .deleted_sessions
                .insert((record.agent.clone(), session.clone()));
        }
        let t_lock = coord.transcript_lock(&record.agent, &session);
        let _t_guard = t_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Err(err) = self.transcript_delete_unlocked(&record.agent, &session) {
            tracing::warn!(error = %err, "删除对话记录失败");
        }
    }

    /// 超出 50 个时按修改时间删最旧的（刚写的那个不删）。
    fn prune(&self, dir: &Path, keep: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| history_file_id(p).is_some())
            .map(|p| {
                let modified = std::fs::metadata(&p)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                (modified, p)
            })
            .collect();
        if files.len() <= MAX_SESSIONS_PER_AGENT {
            return;
        }
        files.sort_by_key(|(modified, _)| *modified);
        let excess = files.len() - MAX_SESSIONS_PER_AGENT;
        for (_, path) in files.into_iter().filter(|(_, p)| p != keep).take(excess) {
            self.drop_transcript_of(&path);
            if let Err(err) = std::fs::remove_file(&path) {
                tracing::warn!(error = %err, "删除超出上限的历史会话失败");
            }
        }
    }
}

/// 会话 id：只允许字母、数字、`-`、`_`，1～64 个字符（拼进文件名，不能带路径）。
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 智能体自己的会话标识（opencode 的 ses_…、codex 的 thread id、Claude 的 UUID）：
/// 只允许字母、数字、`-`、`_`，1～128 个字符；开头必须是字母或数字，免得被当成命令行开关。
pub fn valid_agent_session_id(id: &str) -> bool {
    id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `<id>.json` → `Some(id)`；临时文件和别的文件 → None。
fn history_file_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let id = name.strip_suffix(".json")?;
    valid_id(id).then(|| id.to_string())
}

fn is_transcript_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(TRANSCRIPT_SUFFIX))
}

fn transcript_session_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let sid = name.strip_suffix(TRANSCRIPT_SUFFIX)?;
    valid_agent_session_id(sid).then(|| sid.to_string())
}

fn is_temp_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.') && n.contains(".json.tmp-"))
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, HistoryError> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(HistoryError::NotFound)
        }
        Err(err) => return Err(HistoryError::Io(err.to_string())),
    };
    // 正常写出来的文件不会超过 2 MB；大得离谱的是坏文件，不整个读进内存。
    if meta.len() > (MAX_FILE_BYTES as u64) * 2 {
        return Err(HistoryError::Corrupt("文件超过上限".to_string()));
    }
    std::fs::read(path).map_err(|e| HistoryError::Io(e.to_string()))
}

fn read_record(path: &Path) -> Result<HistoryRecord, HistoryError> {
    let bytes = read_bytes(path)?;
    serde_json::from_slice(&bytes).map_err(|e| HistoryError::Corrupt(e.to_string()))
}

fn read_summary(path: &Path) -> Result<HistorySummary, HistoryError> {
    let bytes = read_bytes(path)?;
    let raw: SummaryOnly =
        serde_json::from_slice(&bytes).map_err(|e| HistoryError::Corrupt(e.to_string()))?;
    Ok(HistorySummary {
        id: raw.id,
        agent: raw.agent,
        title: raw.title,
        created_at: raw.created_at,
        updated_at: raw.updated_at,
        host_label: raw.host_label,
        anchor: raw.anchor,
        message_count: raw.messages.len(),
        resumable: raw.agent_session_id.is_some(),
    })
}

/// 先写同目录下的临时文件再改名（Windows 上 `rename` 会覆盖已有文件）。
fn write_atomically(dir: &Path, path: &Path, bytes: &[u8]) -> Result<(), HistoryError> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(HistoryError::InvalidId)?;
    let temp = dir.join(format!(".{name}.tmp-{}", uuid::Uuid::new_v4().simple()));
    if let Err(err) = std::fs::write(&temp, bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(HistoryError::Io(err.to_string()));
    }
    if let Err(err) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(HistoryError::Io(err.to_string()));
    }
    Ok(())
}

/// 序列化，超过 2 MB 就从最早的消息开始丢；只剩一条还超就截断它的正文。
/// 返回写进文件的字节和最终保留的消息条数。
fn encode_within_limit(mut record: HistoryRecord) -> Result<(Vec<u8>, usize), HistoryError> {
    let encode = |r: &HistoryRecord| -> Result<(Vec<u8>, usize), HistoryError> {
        serde_json::to_vec(r)
            .map(|bytes| (bytes, r.messages.len()))
            .map_err(|e| HistoryError::Io(e.to_string()))
    };
    let (bytes, count) = encode(&record)?;
    if bytes.len() <= MAX_FILE_BYTES {
        return Ok((bytes, count));
    }
    // 每条消息单独算一次大小，一次性算出要丢几条（不反复整篇序列化）。
    let sizes: Vec<usize> = record
        .messages
        .iter()
        .map(|m| serde_json::to_vec(m).map(|b| b.len() + 1).unwrap_or(0))
        .collect();
    let mut over = bytes.len() - MAX_FILE_BYTES;
    let mut drop = 0;
    while over > 0 && drop + 1 < sizes.len() {
        over = over.saturating_sub(sizes[drop]);
        drop += 1;
    }
    record.messages.drain(..drop);
    let (bytes, count) = encode(&record)?;
    if bytes.len() <= MAX_FILE_BYTES {
        return Ok((bytes, count));
    }
    // 只剩一条（或估算有误差）还超：把剩下第一条的正文截到放得下。
    let over = bytes.len() - MAX_FILE_BYTES;
    if let Some(first) = record.messages.first_mut() {
        let text = match first {
            HistoryMessage::User { text } | HistoryMessage::Assistant { text } => text,
            HistoryMessage::Tool { output, .. } => output,
        };
        // JSON 转义会让一个字符占好几个字节，多留些余量。
        let keep = text.len().saturating_sub(over * 6 + 64);
        *text = truncate_bytes(text, keep);
    }
    let (bytes, count) = encode(&record)?;
    if bytes.len() <= MAX_FILE_BYTES {
        return Ok((bytes, count));
    }
    record.messages.clear();
    encode(&record)
}

/// 标题：首条用户消息，空白合并成一个空格，取前 40 个字。
fn title_of(messages: &[HistoryMessage]) -> Option<String> {
    messages.iter().find_map(|m| match m {
        HistoryMessage::User { text } => {
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            (!flat.is_empty()).then(|| flat.chars().take(TITLE_CHARS).collect())
        }
        _ => None,
    })
}

fn sanitize_message(message: HistoryMessage, secrets: &[&str]) -> HistoryMessage {
    match message {
        HistoryMessage::User { text } => HistoryMessage::User {
            text: redact(&text, secrets),
        },
        HistoryMessage::Assistant { text } => HistoryMessage::Assistant {
            text: redact(&text, secrets),
        },
        HistoryMessage::Tool {
            tool,
            input,
            output,
            status,
        } => HistoryMessage::Tool {
            tool: truncate_bytes(&tool, 200),
            input: sanitize_input(input, secrets),
            output: truncate_bytes(&redact(&output, secrets), MAX_TOOL_OUTPUT_BYTES),
            status: truncate_bytes(&status, 32),
        },
    }
}

/// 工具参数摘要：凭据类的键去掉，每个字符串截到 2 KB，密钥替换掉。
fn sanitize_input(value: Value, secrets: &[&str]) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(key, _)| !is_secret_key(key))
                .map(|(key, v)| (key, sanitize_input(v, secrets)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| sanitize_input(v, secrets))
                .collect(),
        ),
        Value::String(text) => Value::String(truncate_bytes(
            &redact(&text, secrets),
            MAX_TOOL_INPUT_FIELD_BYTES,
        )),
        other => other,
    }
}

/// 工具参数的键名像凭据吗（原生窗口显示工具参数前用同一份词表，别各抄一份）。
pub fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_KEY_WORDS.iter().any(|word| lower.contains(word))
}

fn redact(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        // 太短的串（比如空串）替换起来会误伤正文，密钥和令牌都远比这长。
        if secret.len() >= 8 && out.contains(secret) {
            out = out.replace(secret, REDACTED);
        }
    }
    out
}

/// 截到最多 `max` 字节（不切断 UTF-8 字符），截了就加标记。
fn truncate_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let budget = max.saturating_sub(TRUNCATED_MARK.len());
    let mut end = budget.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNCATED_MARK}", &text[..end])
}

/// 现在的毫秒时间戳。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 错误码与结构化参数：界面按它们出当前语言的整句。
impl crate::error::ErrorWithCode for HistoryError {
    fn code(&self) -> &'static str {
        match self {
            HistoryError::InvalidAgent(_) => "history.invalid_agent",
            HistoryError::InvalidId => "history.invalid_id",
            HistoryError::NotFound => "history.not_found",
            HistoryError::Deleted => "history.deleted",
            HistoryError::Corrupt(_) => "history.corrupt",
            HistoryError::Io(_) => "history.io",
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            HistoryError::InvalidAgent(detail)
            | HistoryError::Corrupt(detail)
            | HistoryError::Io(detail) => vec![("detail", detail.clone())],
            HistoryError::InvalidId | HistoryError::NotFound | HistoryError::Deleted => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> (crate::test_util::TestDir, HistoryStore) {
        let dir = crate::test_util::TestDir::new("ai history");
        let store = HistoryStore::new(&dir);
        (dir, store)
    }

    fn draft(id: &str, messages: Vec<HistoryMessage>) -> HistoryDraft {
        HistoryDraft {
            id: id.to_string(),
            host_label: Some("web-1".to_string()),
            anchor: None,
            usage: None,
            messages,
        }
    }

    fn user(text: &str) -> HistoryMessage {
        HistoryMessage::User {
            text: text.to_string(),
        }
    }

    fn assistant(text: &str) -> HistoryMessage {
        HistoryMessage::Assistant {
            text: text.to_string(),
        }
    }

    #[test]
    fn save_then_list_and_load_round_trip() {
        let (dir, store) = store();
        let summary = store
            .save(
                "opencode",
                draft("s1", vec![user("看看磁盘"), assistant("好的")]),
                Some("ses_1".into()),
                &[],
                1000,
            )
            .unwrap()
            .unwrap();
        assert_eq!(summary.title, "看看磁盘");
        assert!(summary.resumable);
        assert!(dir
            .join("ai-history")
            .join("opencode")
            .join("s1.json")
            .is_file());

        let list = store.list("opencode").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].message_count, 2);
        assert_eq!(list[0].host_label.as_deref(), Some("web-1"));
        // 按智能体分开：别的智能体看不到。
        assert!(store.list("codex").unwrap().is_empty());

        let record = store.load("opencode", "s1").unwrap();
        assert_eq!(record.agent_session_id.as_deref(), Some("ses_1"));
        assert_eq!(record.messages.len(), 2);
        assert_eq!(record.created_at, 1000);
    }

    #[test]
    fn resave_keeps_created_at_and_previous_session_id() {
        let (_dir, store) = store();
        store
            .save(
                "codex",
                draft("s1", vec![user("a")]),
                Some("t-1".into()),
                &[],
                1000,
            )
            .unwrap();
        store
            .save(
                "codex",
                draft("s1", vec![user("a"), assistant("b")]),
                None,
                &[],
                2000,
            )
            .unwrap();
        let record = store.load("codex", "s1").unwrap();
        assert_eq!(record.created_at, 1000);
        assert_eq!(record.updated_at, 2000);
        assert_eq!(record.agent_session_id.as_deref(), Some("t-1"));
        // 续接失败换了新会话：新的标识覆盖旧的。
        store
            .save(
                "codex",
                draft("s1", vec![user("a")]),
                Some("t-2".into()),
                &[],
                3000,
            )
            .unwrap();
        assert_eq!(
            store
                .load("codex", "s1")
                .unwrap()
                .agent_session_id
                .as_deref(),
            Some("t-2")
        );
    }

    #[test]
    fn title_is_first_user_message_cut_to_40_chars() {
        let long = "检查".repeat(30);
        let messages = vec![
            assistant("先回复"),
            user(&format!("  {long}\n第二行 ")),
            user("x"),
        ];
        let title = title_of(&messages).unwrap();
        assert_eq!(title.chars().count(), TITLE_CHARS);
        assert!(title.starts_with("检查检查"));
        assert_eq!(title_of(&[assistant("没有用户消息")]), None);
    }

    #[test]
    fn no_user_message_means_nothing_saved() {
        let (dir, store) = store();
        let saved = store
            .save("opencode", draft("s1", vec![assistant("hi")]), None, &[], 1)
            .unwrap();
        assert!(saved.is_none());
        assert!(!dir
            .join("ai-history")
            .join("opencode")
            .join("s1.json")
            .exists());
    }

    #[test]
    fn secrets_are_never_written() {
        let (dir, store) = store();
        let capability = "0123456789abcdef0123456789abcdef";
        let token = "conn-token-very-secret";
        let tool = HistoryMessage::Tool {
            tool: "zeeterm_run_command".into(),
            input: json!({
                "capability": capability,
                "command": "uptime",
                "nested": {"password": "hunter2", "api_key": "k", "path": "/etc"},
                "Authorization": "Bearer x"
            }),
            output: format!("ok {token}"),
            status: "done".into(),
        };
        let messages = vec![user("go"), assistant(&format!("密钥是 {capability}")), tool];
        store
            .save(
                "claude",
                draft("s1", messages),
                None,
                &[capability, token],
                1,
            )
            .unwrap();
        let text =
            std::fs::read_to_string(dir.join("ai-history").join("claude").join("s1.json")).unwrap();
        for leaked in [
            capability,
            token,
            "hunter2",
            "\"capability\"",
            "Authorization",
            "api_key",
        ] {
            assert!(
                !text.contains(leaked),
                "历史文件里不能出现 {leaked}：{text}"
            );
        }
        assert!(text.contains("uptime"));
        assert!(text.contains("/etc"));
        assert!(text.contains(REDACTED));
    }

    #[test]
    fn tool_output_is_cut_to_4kb_and_input_fields_to_2kb() {
        let (_dir, store) = store();
        let tool = HistoryMessage::Tool {
            tool: "zeeterm_write_file".into(),
            input: json!({ "path": "/tmp/a", "content": "中".repeat(5000) }),
            output: "输出".repeat(5000),
            status: "done".into(),
        };
        store
            .save(
                "opencode",
                draft("s1", vec![user("写"), tool]),
                None,
                &[],
                1,
            )
            .unwrap();
        let record = store.load("opencode", "s1").unwrap();
        let HistoryMessage::Tool { input, output, .. } = &record.messages[1] else {
            panic!("第二条应该是工具");
        };
        assert!(output.len() <= MAX_TOOL_OUTPUT_BYTES, "{}", output.len());
        assert!(output.ends_with(TRUNCATED_MARK));
        let content = input["content"].as_str().unwrap();
        assert!(content.len() <= MAX_TOOL_INPUT_FIELD_BYTES);
        assert_eq!(input["path"], "/tmp/a");
    }

    #[test]
    fn oversized_session_drops_oldest_messages_first() {
        let (dir, store) = store();
        // 每条约 300 KB，十条约 3 MB：超出 2 MB，要从最早的开始丢。
        let chunk = "x".repeat(300 * 1024);
        let mut messages = vec![user("最早的一条")];
        for i in 0..10 {
            messages.push(assistant(&format!("{i}:{chunk}")));
        }
        store
            .save("opencode", draft("big", messages), None, &[], 1)
            .unwrap();
        let path = dir.join("ai-history").join("opencode").join("big.json");
        let size = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(size <= MAX_FILE_BYTES, "文件 {size} 字节超过上限");
        let record = store.load("opencode", "big").unwrap();
        // 最新的那条还在，最早的被丢了；标题仍是原来的首条用户消息。
        let last = match record.messages.last().unwrap() {
            HistoryMessage::Assistant { text } => text.clone(),
            _ => panic!(),
        };
        assert!(last.starts_with("9:"));
        assert!(!record
            .messages
            .iter()
            .any(|m| matches!(m, HistoryMessage::User { .. })));
        assert_eq!(record.title, "最早的一条");
    }

    #[test]
    fn single_huge_message_is_truncated_to_fit() {
        let (dir, store) = store();
        let huge = "y".repeat(3 * 1024 * 1024);
        store
            .save("opencode", draft("one", vec![user(&huge)]), None, &[], 1)
            .unwrap();
        let size = std::fs::metadata(dir.join("ai-history").join("opencode").join("one.json"))
            .unwrap()
            .len() as usize;
        assert!(size <= MAX_FILE_BYTES);
    }

    #[test]
    fn keeps_only_the_newest_50_per_agent() {
        let (dir, store) = store();
        let agent_dir = dir.join("ai-history").join("codex");
        for i in 0..(MAX_SESSIONS_PER_AGENT + 3) {
            store
                .save(
                    "codex",
                    draft(&format!("s{i:03}"), vec![user("hi")]),
                    None,
                    &[],
                    i as u64,
                )
                .unwrap();
            // 修改时间要分得开（文件系统时间精度有限）。
            let path = agent_dir.join(format!("s{i:03}.json"));
            let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + i as u64);
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(when).unwrap();
        }
        let list = store.list("codex").unwrap();
        assert_eq!(list.len(), MAX_SESSIONS_PER_AGENT);
        // 最旧的三个被删了。
        for i in 0..3 {
            assert!(
                !agent_dir.join(format!("s{i:03}.json")).exists(),
                "s{i:03} 该被删"
            );
        }
        assert!(agent_dir.join("s003.json").exists());
        // 别的智能体不受影响。
        store
            .save("opencode", draft("o1", vec![user("hi")]), None, &[], 1)
            .unwrap();
        assert_eq!(store.list("opencode").unwrap().len(), 1);
    }

    #[test]
    fn broken_files_are_skipped_not_fatal() {
        let (dir, store) = store();
        store
            .save("opencode", draft("good", vec![user("ok")]), None, &[], 5)
            .unwrap();
        let agent_dir = dir.join("ai-history").join("opencode");
        std::fs::write(agent_dir.join("bad.json"), "{ 坏的").unwrap();
        std::fs::write(agent_dir.join("empty.json"), "").unwrap();
        // 文件名和内容里的 id 对不上（被人改名了）：跳过。
        std::fs::copy(agent_dir.join("good.json"), agent_dir.join("renamed.json")).unwrap();
        std::fs::write(agent_dir.join("notes.txt"), "不是我们的").unwrap();
        let list = store.list("opencode").unwrap();
        assert_eq!(
            list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["good"]
        );
        assert!(matches!(
            store.load("opencode", "bad"),
            Err(HistoryError::Corrupt(_))
        ));
        assert!(matches!(
            store.load("opencode", "nope"),
            Err(HistoryError::NotFound)
        ));
        // 坏文件可以被新的保存覆盖。
        store
            .save("opencode", draft("bad", vec![user("修好")]), None, &[], 6)
            .unwrap();
        assert_eq!(store.load("opencode", "bad").unwrap().title, "修好");
    }

    #[test]
    fn rejects_unknown_agents_and_path_like_ids() {
        let (_dir, store) = store();
        for id in ["../x", "a/b", "a\\b", "", "a.json", &"x".repeat(65)] {
            assert!(
                matches!(
                    store.save("opencode", draft(id, vec![user("hi")]), None, &[], 1),
                    Err(HistoryError::InvalidId)
                ),
                "id {id:?} 应被拒绝"
            );
        }
        assert!(matches!(
            store.list("../etc"),
            Err(HistoryError::InvalidAgent(_))
        ));
        assert!(matches!(
            store.load("other", "s1"),
            Err(HistoryError::InvalidAgent(_))
        ));
    }

    #[test]
    fn delete_and_clear_only_touch_our_files() {
        let (dir, store) = store();
        store
            .save("opencode", draft("a", vec![user("1")]), None, &[], 1)
            .unwrap();
        store
            .save("codex", draft("b", vec![user("2")]), None, &[], 1)
            .unwrap();
        store
            .save("claude", draft("c", vec![user("3")]), None, &[], 1)
            .unwrap();
        store.delete("opencode", "a").unwrap();
        store.delete("opencode", "a").unwrap();
        assert!(store.list("opencode").unwrap().is_empty());
        let other = dir.join("ai-history").join("codex").join("keep.txt");
        std::fs::write(&other, "x").unwrap();
        assert_eq!(store.clear().unwrap(), 2);
        assert!(store.list("codex").unwrap().is_empty());
        assert!(store.list("claude").unwrap().is_empty());
        assert!(other.exists(), "别的文件不碰");
    }

    #[test]
    fn no_temp_files_left_after_save() {
        let (dir, store) = store();
        store
            .save("opencode", draft("a", vec![user("1")]), None, &[], 1)
            .unwrap();
        store
            .save("opencode", draft("a", vec![user("2")]), None, &[], 2)
            .unwrap();
        let names: Vec<String> = std::fs::read_dir(dir.join("ai-history").join("opencode"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.json".to_string()]);
    }

    #[test]
    fn anchor_round_trips_and_old_files_without_it_still_load() {
        let (dir, store) = store();
        let mut d = draft("a1", vec![user("看看磁盘"), assistant("好的")]);
        d.anchor = Some(HistoryAnchor {
            host_id: Some(7),
            name: "  web-1 ".into(),
        });
        let summary = store.save("claude", d, None, &[], 1000).unwrap().unwrap();
        let expected = HistoryAnchor {
            host_id: Some(7),
            name: "web-1".into(),
        };
        assert_eq!(summary.anchor.as_ref(), Some(&expected));
        assert_eq!(
            store.list("claude").unwrap()[0].anchor,
            Some(expected.clone())
        );
        assert_eq!(store.load("claude", "a1").unwrap().anchor, Some(expected));

        // 快速连接：没有主机 id，只有中性的占位名。
        let mut quick = draft("a2", vec![user("x")]);
        quick.anchor = Some(HistoryAnchor {
            host_id: None,
            name: "快速连接".into(),
        });
        store.save("claude", quick, None, &[], 2000).unwrap();
        assert_eq!(
            store.load("claude", "a2").unwrap().anchor.unwrap().host_id,
            None
        );

        // 空名字 = 没有锚定。
        let mut blank = draft("a3", vec![user("x")]);
        blank.anchor = Some(HistoryAnchor {
            host_id: Some(1),
            name: "   ".into(),
        });
        assert_eq!(
            store
                .save("claude", blank, None, &[], 3000)
                .unwrap()
                .unwrap()
                .anchor,
            None
        );

        // 旧文件（没有 anchor 字段）：照常读，按"没有锚定"处理。
        let old = r#"{"version":1,"id":"old1","agent":"claude","title":"旧的","created_at":5,
            "updated_at":6,"host_label":"web-1","messages":[{"kind":"user","text":"旧的"}]}"#;
        std::fs::write(dir.join("ai-history").join("claude").join("old1.json"), old).unwrap();
        let record = store.load("claude", "old1").unwrap();
        assert_eq!(record.anchor, None);
        assert_eq!(record.host_label.as_deref(), Some("web-1"));
        let listed = store.list("claude").unwrap();
        let old_row = listed.iter().find(|row| row.id == "old1").unwrap();
        assert_eq!(old_row.anchor, None);
    }

    #[test]
    fn usage_round_trips_and_old_files_without_it_still_load() {
        let (dir, store) = store();
        let usage = ContextUsage {
            used: 4_511,
            window: Some(200_000),
            window_estimated: true,
            input: Some(2),
            output: Some(5),
            cache_read: Some(3_719),
            cache_write: Some(790),
            model: Some("claude-opus-5-5".into()),
        };
        let mut d = draft("u1", vec![user("看看磁盘"), assistant("好的")]);
        d.usage = Some(usage.clone());
        store.save("claude", d, None, &[], 1000).unwrap();
        assert_eq!(store.load("claude", "u1").unwrap().usage, Some(usage));
        // 没有用量的对话：存成没有。
        store
            .save("claude", draft("u2", vec![user("x")]), None, &[], 2000)
            .unwrap();
        assert_eq!(store.load("claude", "u2").unwrap().usage, None);
        // 旧文件：没有 usage 字段，照常读；用量里缺的可选项也能读（向后兼容）。
        let old = r#"{"version":1,"id":"old2","agent":"claude","title":"旧的","created_at":5,
            "updated_at":6,"messages":[{"kind":"user","text":"旧的"}],"usage":{"used":9}}"#;
        std::fs::write(dir.join("ai-history").join("claude").join("old2.json"), old).unwrap();
        let loaded = store.load("claude", "old2").unwrap().usage.unwrap();
        assert_eq!((loaded.used, loaded.window, loaded.model), (9, None, None));
    }

    #[test]
    fn host_label_is_trimmed_and_capped() {
        let (_dir, store) = store();
        let mut d = draft("a", vec![user("1")]);
        d.host_label = Some(format!("  {}  ", "h".repeat(300)));
        let summary = store.save("opencode", d, None, &[], 1).unwrap().unwrap();
        assert_eq!(summary.host_label.unwrap().len(), HOST_LABEL_CHARS);
        let mut d = draft("b", vec![user("1")]);
        d.host_label = Some("   ".into());
        let summary = store.save("opencode", d, None, &[], 1).unwrap().unwrap();
        assert_eq!(summary.host_label, None);
    }

    #[test]
    fn agent_session_ids_only_take_plain_identifiers() {
        for ok in ["ses_01JABC", "0b7c1e2a-55f4-4c1d-9a8e-1f2b3c4d5e6f", "t-1"] {
            assert!(valid_agent_session_id(ok), "{ok}");
        }
        for bad in [
            "",
            "--dangerously-skip-permissions",
            "-x",
            "_x",
            "a b",
            "x;rm -rf /",
            "a/b",
            "é",
        ] {
            assert!(!valid_agent_session_id(bad), "{bad:?}");
        }
        assert!(!valid_agent_session_id(&"a".repeat(129)));
    }

    // ---------- 内置助手的完整对话记录（V2-A3）----------

    fn seeded(store: &HistoryStore, id: &str, session: &str) {
        store
            .save(
                "builtin",
                draft(id, vec![user("看看磁盘"), assistant("好的")]),
                Some(session.to_string()),
                &[],
                1_000,
            )
            .expect("存历史")
            .expect("有用户消息");
        store
            .transcript_save("builtin", session, br#"{"version":1}"#)
            .expect("存对话记录");
    }

    #[test]
    fn builtin_transcripts_round_trip_and_stay_out_of_the_session_list() {
        let (_dir, store) = store();
        assert_eq!(store.transcript_load("builtin", "bi_one").unwrap(), None);
        store
            .transcript_save("builtin", "bi_one", b"payload-1")
            .unwrap();
        store
            .transcript_save("builtin", "bi_one", b"payload-2")
            .unwrap();
        assert_eq!(
            store
                .transcript_load("builtin", "bi_one")
                .unwrap()
                .as_deref(),
            Some(&b"payload-2"[..])
        );
        // 对话记录不是历史会话：列表里没有它，也不算会话数。
        assert!(store.list("builtin").unwrap().is_empty());
        store.transcript_delete("builtin", "bi_one").unwrap();
        store.transcript_delete("builtin", "bi_one").unwrap();
        assert_eq!(store.transcript_load("builtin", "bi_one").unwrap(), None);
    }

    #[test]
    fn transcript_ids_are_validated_like_agent_session_ids() {
        let (_dir, store) = store();
        for bad in ["", "../x", "a/b", "-flag", "a.b", &"x".repeat(129)] {
            assert!(
                matches!(
                    store.transcript_save("builtin", bad, b"x"),
                    Err(HistoryError::InvalidId)
                ),
                "{bad}"
            );
            assert!(store.transcript_load("builtin", bad).is_err(), "{bad}");
        }
        assert!(matches!(
            store.transcript_save("nope", "bi_ok", b"x"),
            Err(HistoryError::InvalidAgent(_))
        ));
    }

    #[test]
    fn deleting_a_history_session_deletes_its_transcript() {
        let (_dir, store) = store();
        seeded(&store, "h1", "bi_a");
        seeded(&store, "h2", "bi_b");
        store.delete("builtin", "h1").unwrap();
        assert_eq!(store.transcript_load("builtin", "bi_a").unwrap(), None);
        assert!(store.transcript_load("builtin", "bi_b").unwrap().is_some());
        assert_eq!(store.list("builtin").unwrap().len(), 1);
    }

    #[test]
    fn clearing_the_history_clears_transcripts_without_counting_them() {
        let (_dir, store) = store();
        seeded(&store, "h1", "bi_a");
        seeded(&store, "h2", "bi_b");
        store.transcript_save("builtin", "bi_orphan", b"x").unwrap();
        assert_eq!(store.clear().unwrap(), 2, "只数历史会话");
        for session in ["bi_a", "bi_b", "bi_orphan"] {
            assert_eq!(store.transcript_load("builtin", session).unwrap(), None);
        }
    }

    #[test]
    fn pruning_old_sessions_takes_their_transcripts_with_them() {
        let (_dir, store) = store();
        for i in 0..(MAX_SESSIONS_PER_AGENT + 3) {
            seeded(&store, &format!("h{i:03}"), &format!("bi_{i:03}"));
            // 修改时间要有先后，最旧的先被清掉。
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let kept = store.list("builtin").unwrap();
        assert_eq!(kept.len(), MAX_SESSIONS_PER_AGENT);
        for i in 0..3 {
            assert_eq!(
                store
                    .transcript_load("builtin", &format!("bi_{i:03}"))
                    .unwrap(),
                None,
                "最旧的 {i} 号会话被清掉，它的对话记录也该走"
            );
        }
        assert!(store
            .transcript_load("builtin", &format!("bi_{:03}", MAX_SESSIONS_PER_AGENT + 2))
            .unwrap()
            .is_some());
    }

    #[test]
    fn a_broken_history_file_does_not_stop_the_transcript_cleanup_of_others() {
        let (_dir, store) = store();
        seeded(&store, "h1", "bi_a");
        std::fs::write(store.root().join("builtin").join("h2.json"), b"{ broken").unwrap();
        store.delete("builtin", "h2").unwrap();
        store.delete("builtin", "h1").unwrap();
        assert_eq!(store.transcript_load("builtin", "bi_a").unwrap(), None);
    }

    #[test]
    fn deleted_history_and_transcript_cannot_be_written_back() {
        let (_dir, store) = store();
        seeded(&store, "h1", "bi_a");
        store.delete("builtin", "h1").unwrap();

        let _ = store.save(
            "builtin",
            draft("h1", vec![user("迟到的保存")]),
            Some("bi_a".to_owned()),
            &[],
            2_000,
        );
        let _ = store.transcript_save("builtin", "bi_a", br#"{"version":1,"late":true}"#);

        assert!(
            store.load("builtin", "h1").is_err(),
            "已删除的历史不能被迟到的保存写回"
        );
        assert_eq!(
            store.transcript_load("builtin", "bi_a").unwrap(),
            None,
            "已删除的内置助手完整记录不能被写回"
        );
    }

    #[test]
    fn out_of_order_saves_never_let_older_overwrite_newer() {
        let (_dir, store) = store();
        let epoch = store.current_clear_epoch();
        let seq_old = store.next_save_seq();
        let seq_new = store.next_save_seq();

        // 两次保存倒着完成：较新的 seq_new 先落盘，较旧的 seq_old 后到。
        store
            .save_ordered(
                "claude",
                draft("h1", vec![user("第一句"), assistant("新版回复")]),
                None,
                &[],
                2_000,
                seq_new,
                epoch,
            )
            .unwrap()
            .expect("新保存应写入");
        let stale = store
            .save_ordered(
                "claude",
                draft("h1", vec![user("第一句"), assistant("旧版回复")]),
                None,
                &[],
                1_000,
                seq_old,
                epoch,
            )
            .unwrap();
        assert!(stale.is_none(), "较旧序号的保存必须被跳过");
        let rec = store.load("claude", "h1").unwrap();
        assert_eq!(
            rec.messages,
            vec![user("第一句"), assistant("新版回复")],
            "旧保存绝不能盖掉新内容"
        );
    }

    #[test]
    fn clear_blocks_queued_save_and_transcript_from_writing_back() {
        let (_dir, store) = store();
        seeded(&store, "h1", "bi_a");
        let epoch_before = store.current_clear_epoch();
        let seq_queued = store.next_save_seq();

        assert_eq!(store.clear().unwrap(), 1);

        assert!(matches!(
            store.save_ordered(
                "builtin",
                draft("h1", vec![user("排队里的保存")]),
                Some("bi_a".to_owned()),
                &[],
                3_000,
                seq_queued,
                epoch_before,
            ),
            Err(HistoryError::Deleted)
        ));
        assert!(matches!(
            store.transcript_save_guarded("builtin", "bi_a", br#"{"version":1}"#, epoch_before),
            Err(HistoryError::Deleted)
        ));
        assert!(store.list("builtin").unwrap().is_empty());
        assert_eq!(store.transcript_load("builtin", "bi_a").unwrap(), None);
    }
}
