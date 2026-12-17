//! 智能体的发现（通用，AI-2b 重写；R-2 第 2 节补齐常见安装方式）。
//!
//! 规则（2026-10-16 用户决定）：
//! - **默认自动**：按下面的顺序找第一个 `--version` 能跑通的候选
//! - **手动指定只是兜底**：给了设置路径就只用它，坏了报错、**不回退到自动**
//! - 找到 `.cmd` / `.bat` / `.ps1` / scoop 的 `.shim` 时先拆出里面引用的真实 exe，
//!   直接启动 exe；winget Links 里的符号链接也解析到真实 exe
//!
//! 候选顺序：数据目录 `tools\<智能体>\` → PATH → 常见安装位置。常见安装位置覆盖
//! 包管理器（npm / pnpm / yarn / bun，**问命令要真实全局目录**）、Node 版本管理器
//! （nvm-windows / fnm / volta）、winget、scoop、chocolatey 和各家的官方安装包。
//!
//! 模块做成通用的：AI-3（codex）、AI-4（Claude Code）各提供自己的 [`AgentSpec`]。
//! opencode 自己那份在 [`OPENCODE`]。
//!
//! # Linux / Unix
//!
//! 顺序相同：设置里手动指定 → 数据目录 `tools/<智能体>/` → `PATH` → 各家官方安装位置
//! （[`AgentSpec::unix_extra_bins`]）→ npm / pnpm / yarn / bun / volta 的全局目录。
//! 区别只在"什么算可运行"：Unix 没有扩展名，只认**可执行的普通文件**（`mode & 0o111`，
//! 符号链接跟到目标上判断）；npm 的全局 bin 是指向包内脚本 / 二进制的符号链接，
//! 解析符号链接之后如果落在 Node 脚本（shebang 是 node）上，就顺着包目录找真正的
//! 原生二进制直接启动——和 Windows 上"拆 `.cmd` 找 `codex.exe`"同一个目的：
//! 从桌面启动的 ZeeTerm 的 `PATH` 里常常没有 nvm / volta 的 `node`，
//! 经 `#!/usr/bin/env node` 启动会失败；绕开 node 外壳也少一层要转发信号的中间进程。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde::Serialize;

/// 版本探测的超时（冷启动慢的机器上给足）。
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// 问包管理器要全局目录时的超时（问不到就跳过，不能让发现卡住）。
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// 一个智能体的发现规则。
pub struct AgentSpec {
    /// 命令名（不带扩展名），例如 `opencode`。
    pub command: &'static str,
    /// 一键下载装的位置：`<数据目录>\tools\<子目录>\`（为空表示不提供下载）。
    pub tools_subdir: &'static str,
    /// 官方安装脚本 / 独立安装包的位置：`(环境变量名, 相对子路径)`。
    ///
    /// 子路径为空表示**环境变量本身就是那个目录**（例如 codex 的
    /// `$CODEX_INSTALL_DIR`）。环境变量没设就跳过这一条。
    pub extra_bins: &'static [(&'static str, &'static str)],
    /// Unix 上的官方安装位置：`(基准, 相对子路径)`，子路径用 `/` 分隔，空表示基准本身。
    pub unix_extra_bins: &'static [(UnixBase, &'static str)],
    /// 最低可用版本；低于它时提示"版本过低，建议下载新版"。
    pub minimum_version: Option<(u64, u64, u64)>,
}

/// [`AgentSpec::unix_extra_bins`] 的基准目录。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnixBase {
    /// 用户家目录（`std::env::home_dir()`）。
    Home,
    /// 某个环境变量指向的目录（没设就跳过）。
    Env(&'static str),
}

/// opencode 的发现规则。
pub const OPENCODE: AgentSpec = AgentSpec {
    command: "opencode",
    tools_subdir: "opencode",
    // 官方安装脚本装到 `~\.opencode\bin`（设计 2.5）。
    extra_bins: &[("USERPROFILE", ".opencode\\bin")],
    // 官方安装脚本（`opencode.ai/install`）装到 `~/.opencode/bin`。
    unix_extra_bins: &[(UnixBase::Home, ".opencode/bin")],
    // 1.17.x 在共享数据目录上有 SQLite 外键 bug，1.19.0 没有（见 AI-2 报告）。
    minimum_version: Some((1, 19, 0)),
};

/// Claude Code 的发现规则（AI-4）。
///
/// 主要来源是 npm 全局目录（`claude.ps1` / `claude.cmd`，shim 里直接引用
/// `node_modules\@anthropic-ai\claude-code\bin\claude.exe`）和官方安装脚本的位置
/// `%USERPROFILE%\.local\bin`（设计 2.5）。最低版本 2.0.41 的依据见报告 AI-4 第 1 节。
pub const CLAUDE: AgentSpec = AgentSpec {
    command: "claude",
    tools_subdir: "claude",
    extra_bins: &[("USERPROFILE", ".local\\bin")],
    // 原生安装器放 `~/.local/bin/claude`（符号链接）；老的"本地安装"在 `~/.claude/local/`。
    unix_extra_bins: &[
        (UnixBase::Home, ".local/bin"),
        (UnixBase::Home, ".claude/local"),
    ],
    minimum_version: Some(crate::ai::agent::claude::config::MIN_VERSION),
};

/// codex 的发现规则（AI-3）。
///
/// 主要来源是 npm 全局目录（`codex.ps1` / `codex.cmd` / 裸 shim），要拆到真正的
/// `codex.exe`（见 [`resolve_launch_path`]）；独立安装包（官方
/// `releases.openai.com/codex/install.ps1`）装到 `$CODEX_INSTALL_DIR`，没设就是
/// `%LOCALAPPDATA%\Programs\OpenAI\Codex\bin`。最低版本 0.144.0 的依据见报告 AI-3
/// 第 1 节（0.144.0 实测通过）。
pub const CODEX: AgentSpec = AgentSpec {
    command: "codex",
    tools_subdir: "codex",
    extra_bins: &[
        ("CODEX_INSTALL_DIR", ""),
        ("LOCALAPPDATA", "Programs\\OpenAI\\Codex\\bin"),
    ],
    // 独立安装包装到 `$CODEX_INSTALL_DIR`，没设就是 `~/.local/bin`。
    unix_extra_bins: &[
        (UnixBase::Env("CODEX_INSTALL_DIR"), ""),
        (UnixBase::Home, ".local/bin"),
    ],
    minimum_version: Some(crate::ai::agent::codex::startup::MIN_VERSION),
};

/// 候选是从哪儿找到的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoverySource {
    /// 设置里手动指定的路径。
    Setting,
    /// 数据目录下 tools\<智能体>\（一键下载装在这）。
    ToolsDir,
    /// 系统 PATH。
    Path,
    /// 其他常见安装位置（npm/pnpm/volta/scoop 全局、官方脚本目录）。
    KnownLocation,
}

/// 被跳过的旧安装（版本低于最低要求，但后面找到了可用的）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedOlder {
    /// `--version` 输出。
    pub version: String,
    /// 这个旧版本是从哪儿找到的（界面据此说"PATH 上还有一个旧版本 x.y.z"）。
    pub source: DiscoverySource,
}

/// 找到的安装。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentInstall {
    /// 可执行文件（或 `.cmd` 包装脚本）的路径。
    pub path: String,
    /// `--version` 输出。
    pub version: String,
    pub source: DiscoverySource,
    /// 是不是没能拆出真实 exe 的 `.cmd` / `.bat`（标准库会经 cmd.exe 启动它）。
    pub needs_shell: bool,
    /// 自动发现的结果（手动指定时为 false）。
    pub auto: bool,
    /// 版本低于最低要求（仅在 [`AgentSpec::minimum_version`] 设了时可能为 true）。
    pub too_old: bool,
    /// 前面找到过、但版本低于最低要求所以被跳过的那个安装（R-2 遗留 3 / M3-1 第 0 节）：
    /// 有它就说明"能用的是后面那个"，界面据此提示旧版本的存在。没有就是 `None`。
    pub skipped_older: Option<SkippedOlder>,
    /// 前面找到过、但主版本暂不支持（如 opencode 2.x）所以被跳过的那个安装：
    /// 后面找到了可用版本（如 1.x）时记下它，界面据此提示；全部候选都暂不支持时为 `None`。
    #[serde(default)]
    pub skipped_unsupported: Option<SkippedOlder>,
}

/// 一键下载的安装目录：`<数据目录>\tools\<智能体>\`。
pub fn tools_dir(data_dir: &Path, spec: &AgentSpec) -> PathBuf {
    data_dir.join("tools").join(spec.tools_subdir)
}

/// 找可用的智能体。
///
/// - `setting` 有值（去掉空白后非空）：**只用**它，路径不存在 / 探不通都返回 `Err`，
///   绝不回退到自动（用户明确指定了就按指定的来）。
/// - `setting` 为空：按"自动发现为主"的顺序找，找到第一个可用的返回 `Ok(Some(_))`；
///   哪儿都没有返回 `Ok(None)`。
pub async fn discover(
    spec: &AgentSpec,
    setting: Option<&str>,
    data_dir: &Path,
) -> Result<Option<AgentInstall>, String> {
    let env = EnvView::from_process().await;
    discover_with_env(spec, setting, data_dir, &env).await
}

/// 某个候选是否命中暂不支持的主版本（目前仅 opencode 检查 `unsupported_version_reason`，
/// 其他智能体不受影响）。
fn is_unsupported_candidate(spec: &AgentSpec, version: &str) -> bool {
    spec.command == OPENCODE.command
        && super::opencode::unsupported_version_reason(version).is_some()
}

/// 同 [`discover`]，但发现环境由调用方给（单测用假的 PATH / 目录表）。
///
/// 顺序规则：**版本太旧或暂不支持（opencode 2.x）的候选不拦路**——PATH 上排在前面的候选
/// 不能用时继续往后找，找到可用的就用它，并把跳过的候选分别记进
/// [`AgentInstall::skipped_older`] / [`AgentInstall::skipped_unsupported`]；所有候选都太旧或
/// 都暂不支持时再回退（有 1.x 旧版本优先于 2.x 暂不支持版本），界面据此给明确提示。
/// 手动在设置里指定路径的不跳过：指定的就是 2.x 就直接返回让上层拦截并提示。
pub async fn discover_with_env(
    spec: &AgentSpec,
    setting: Option<&str>,
    data_dir: &Path,
    env: &EnvView,
) -> Result<Option<AgentInstall>, String> {
    if let Some(raw) = setting {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if !path.is_file() {
                return Err(format!("手动指定的路径不存在：{}", spec.command));
            }
            return match probe(spec, &path, DiscoverySource::Setting, false).await {
                Ok(install) => Ok(Some(install)),
                Err(err) => Err(format!("手动指定的 {} 不能用：{err}", spec.command)),
            };
        }
    }

    let mut older: Option<AgentInstall> = None;
    let mut unsupported: Option<AgentInstall> = None;
    for candidate in auto_candidates(spec, data_dir, env) {
        let source = classify_source(&candidate.path, data_dir, spec, candidate.source);
        let Ok(install) = probe(spec, &candidate.path, source, true).await else {
            continue;
        };
        if is_unsupported_candidate(spec, &install.version) {
            // 暂不支持（如 opencode 2.x）：记下第一个，继续找后面可用的 1.x。
            if unsupported.is_none() {
                unsupported = Some(install);
            }
            continue;
        }
        if !install.too_old {
            let skipped_older = older.map(|old| SkippedOlder {
                version: old.version,
                source: old.source,
            });
            let skipped_unsupported = unsupported.map(|skip| SkippedOlder {
                version: skip.version,
                source: skip.source,
            });
            return Ok(Some(AgentInstall {
                skipped_older,
                skipped_unsupported,
                ..install
            }));
        }
        // 太旧：记下第一个（界面提示用的就是它），继续找后面的候选。
        if older.is_none() {
            older = Some(install);
        }
    }
    if let Some(mut old) = older {
        old.skipped_unsupported = unsupported.map(|skip| SkippedOlder {
            version: skip.version,
            source: skip.source,
        });
        return Ok(Some(old));
    }
    Ok(unsupported)
}

/// 只探测一个指定路径（设置页「检测」按钮，以及手动模式）。
pub async fn probe_path(spec: &AgentSpec, path: &Path) -> Result<AgentInstall, String> {
    if !path.is_file() {
        return Err(format!("路径不存在：{}", path.display()));
    }
    probe(spec, path, DiscoverySource::Setting, false)
        .await
        .map_err(|e| e.to_string())
}

/// 发现用的环境视图（R-2 第 2 节）。
///
/// 为什么要抽这一层：路径里带空格和中文、装在偏僻位置的情况必须能单测，而单测
/// 不能改真实的环境变量（用例并行跑会互相干扰），也不能真的去问包管理器。
/// 生产用 [`EnvView::from_process`]，单测用 [`EnvView::fake`] 造一份假环境。
pub struct EnvView {
    /// 环境变量（名字统一大写；Windows 上环境变量名不区分大小写）。
    vars: Vec<(String, String)>,
    /// 问包管理器要来的全局目录（`npm config get prefix` 这类命令的结果）。
    manager_dirs: Vec<PathBuf>,
    /// 用户家目录（Unix 上的官方安装位置和各家默认全局目录都挂在它下面）。
    #[cfg(unix)]
    home: Option<PathBuf>,
}

/// 环境变量快照：名字统一大写，名字或值不是合法 UTF-8 的整项跳过。
///
/// 不能用 `std::env::vars()`：它遇到非 UTF-8 的变量会 panic，而这个函数在打开智能体面板时就会跑
/// （Linux / macOS 上环境变量可以是任意字节）。发现逻辑只关心 `PATH` 之类的普通变量，
/// 读不了的项按"不确定"处理，跳过即可。
fn vars_from_os(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(String, String)> {
    vars.filter_map(|(name, value)| {
        Some((
            name.into_string().ok()?.to_ascii_uppercase(),
            value.into_string().ok()?,
        ))
    })
    .collect()
}

impl EnvView {
    /// 真实环境：快照进程环境变量 + 问一次包管理器（进程内缓存，问不到就算了）。
    pub async fn from_process() -> Self {
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut vars = vars_from_os(std::env::vars_os());
        // macOS：Finder / Dock 启动的程序拿不到登录 shell 设置的 PATH，换成合并后的那份再找。
        #[cfg(target_os = "macos")]
        {
            let merged = agent_path().to_string_lossy().into_owned();
            vars.retain(|(name, _)| name != "PATH");
            vars.push(("PATH".to_owned(), merged));
        }
        Self {
            vars,
            manager_dirs: package_manager_dirs().await.clone(),
            #[cfg(unix)]
            home: std::env::home_dir().filter(|home| !home.as_os_str().is_empty()),
        }
    }

    /// 单测用：环境变量（含 `PATH`）和包管理器目录都由调用方给。
    pub fn fake(vars: &[(&str, &str)], manager_dirs: &[&str]) -> Self {
        Self {
            vars: vars
                .iter()
                .map(|(name, value)| (name.to_ascii_uppercase(), (*value).to_string()))
                .collect(),
            manager_dirs: manager_dirs.iter().map(PathBuf::from).collect(),
            // 假环境里家目录就是 `HOME` 变量（没给就没有家目录）。
            #[cfg(unix)]
            home: vars
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("HOME"))
                .map(|(_, value)| PathBuf::from(value)),
        }
    }

    /// 取一个环境变量（名字大小写不敏感；空字符串当没设）。
    pub fn var(&self, name: &str) -> Option<&str> {
        let wanted = name.to_ascii_uppercase();
        self.vars
            .iter()
            .find(|(key, _)| *key == wanted)
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.trim().is_empty())
    }

    /// 某个环境变量指向的目录，再拼一层子路径（子路径为空就用它本身）。
    fn dir_of(&self, name: &str, sub: &str) -> Option<PathBuf> {
        let base = PathBuf::from(self.var(name)?);
        Some(if sub.is_empty() { base } else { base.join(sub) })
    }

    /// `%LOCALAPPDATA%` / `%APPDATA%` / `%USERPROFILE%` 下的一个子目录。
    #[cfg(windows)]
    fn local_dir(&self, name: &str, sub: &str) -> Option<PathBuf> {
        self.dir_of(name, sub)
    }

    /// 家目录下的一个子目录（`sub` 用 `/` 分隔）。
    #[cfg(unix)]
    fn home_dir(&self, sub: &str) -> Option<PathBuf> {
        let home = self.home.as_ref()?;
        Some(join_slashed(home, sub))
    }
}

/// 把 `/` 分隔的相对子路径拼到 `base` 上（子路径为空就是 `base` 本身）。
///
/// 用 `join` 一段一段拼，不手写分隔符——别处的路径常量都是 `/` 写法，
/// 这样在哪个平台上都得到那个平台的写法。
#[cfg(unix)]
fn join_slashed(base: &Path, sub: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in sub.split('/').filter(|part| !part.is_empty()) {
        out.push(part);
    }
    out
}

/// 问包管理器要全局目录（npm / pnpm / yarn / bun），**进程内只问一次**。
///
/// 为什么不只猜默认路径：`npm config get prefix` 会读用户自己的 `.npmrc`，
/// 有人把 prefix 改到别的盘（R-2 第 2 节）；换用 yarn / bun 装的话默认路径也
/// 各不相同。问不到的（没装这个工具）就跳过，默认路径在 [`known_dirs`] 里兜底。
async fn package_manager_dirs() -> &'static Vec<PathBuf> {
    static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    if let Some(dirs) = DIRS.get() {
        return dirs;
    }
    let mut found = Vec::new();
    for (program, args) in [
        ("npm", &["config", "get", "prefix"][..]),
        ("pnpm", &["bin", "-g"][..]),
        ("yarn", &["global", "bin"][..]),
        ("bun", &["pm", "bin", "-g"][..]),
    ] {
        if let Some(dir) = query_dir(program, args).await {
            // npm 问到的是前缀：Windows 上可执行文件就在前缀里，Unix 上在前缀下的 `bin/`。
            let dir = if cfg!(unix) && program == "npm" {
                dir.join("bin")
            } else {
                dir
            };
            if !found.contains(&dir) {
                found.push(dir);
            }
        }
    }
    // 并发时可能别人先填好了：用先到的那份，两份内容本来就一样。
    DIRS.get_or_init(|| found)
}

/// 跑一条命令问一个目录；输出取最后一行非空文本。
///
/// 只认 stdout：pnpm 这类工具在"全局目录不在 PATH 里"时会把警告写到 stderr
/// （实测 `pnpm bin -g` 就是），拿 stderr 当目录就错了。
async fn query_dir(program: &str, args: &[&str]) -> Option<PathBuf> {
    let mut cmd = tokio::process::Command::new(program);
    // macOS：`npm` 这类命令本身也只在登录 shell 的 PATH 里（子进程的 PATH 也用于查找程序）。
    #[cfg(target_os = "macos")]
    cmd.env("PATH", agent_path());
    cmd.args(args);
    hide_console(&mut cmd);
    // stderr 也会被（封顶地）读掉丢弃：执行器统一接管输出管道。
    let output = super::short_probe::run(cmd, QUERY_TIMEOUT).await.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = crate::ai::agent::text::text_lossy(&output.stdout);
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    let dir = PathBuf::from(line);
    dir.is_dir().then_some(dir)
}

/// 候选实际算哪一类来源：路径落在数据目录的 tools 下就是"一键下载装的"，不管它是从 PATH、
/// 常见位置还是别处找到的，也不管写的是 8.3 短路径还是长路径（规范化之后再比较）。
fn classify_source(
    path: &Path,
    data_dir: &Path,
    spec: &AgentSpec,
    declared: DiscoverySource,
) -> DiscoverySource {
    let tools = tools_dir(data_dir, spec);
    if crate::pathnorm::is_within(&tools, path) {
        DiscoverySource::ToolsDir
    } else {
        declared
    }
}

/// 一个待探测的候选。
struct Candidate {
    path: PathBuf,
    source: DiscoverySource,
}

/// "自动发现为主"的候选顺序：tools 目录 → PATH → 常见安装位置。
///
/// `ZEETERM_AGENT_HIDE_LOCAL`（截图脚本用）置位时跳过 PATH 和常见位置，只找数据目录
/// 下的 tools——这样就能在"本机装了 opencode"的机器上拍出"没找到 opencode"的画面。
fn auto_candidates(spec: &AgentSpec, data_dir: &Path, env: &EnvView) -> Vec<Candidate> {
    let mut out = Vec::new();

    // 1. 数据目录下的 tools\<智能体>\（一键下载装的位置）。
    let tools = tools_dir(data_dir, spec);
    for path in tools_candidate_names(spec, &tools) {
        out.push(Candidate {
            path,
            source: DiscoverySource::ToolsDir,
        });
    }

    // 2. PATH：同一目录里对每个名字，先 .exe/.cmd/.bat/.com，再裸 shim。
    if hide_local() {
        return out;
    }
    if let Some(paths) = env.var("PATH") {
        for dir in std::env::split_paths(std::ffi::OsStr::new(paths)) {
            // PATH 里的空项 / 相对项意思是"当前目录"：GUI 应用的工作目录不可控，
            // 在那里找到的"智能体"不能拿来运行（工作目录里的 `claude.cmd` 不能被当成智能体），
            // Windows 上只带根不带盘符、或只带盘符不带根（`C:foo`）的写法同样依赖当前目录 / 当前盘，
            // `is_absolute` 一并排除。
            if !dir.is_absolute() {
                continue;
            }
            for path in runnable_names(spec, &dir) {
                out.push(Candidate {
                    path,
                    source: DiscoverySource::Path,
                });
            }
        }
    }

    // 3. 其他常见位置。
    for dir in known_dirs(spec, env) {
        for path in runnable_names(spec, &dir) {
            out.push(Candidate {
                path,
                source: DiscoverySource::KnownLocation,
            });
        }
    }
    // 3b. winget 的包目录（`Packages\<包>\...`）：包名带版本和哈希，只能扫。
    #[cfg(windows)]
    {
        for path in winget_package_exes(spec, env) {
            out.push(Candidate {
                path,
                source: DiscoverySource::KnownLocation,
            });
        }
    }

    out
}

/// 截图脚本用的开关：跳过本机 PATH 和常见安装位置。
///
/// 测试钩子只在 debug 构建里读；发行版里一个环境变量就能让「找不到智能体」，不该留这条路。
fn hide_local() -> bool {
    hide_local_with(cfg!(debug_assertions), |name| {
        std::env::var_os(name).is_some()
    })
}

/// 把「钩子是否生效」和「真正去读环境变量」拆开：`enabled` 为假时不会调用 `is_set`，
/// 这样 release 配置下的行为在 debug 构建的测试里也能直接断言。
fn hide_local_with(enabled: bool, is_set: impl FnOnce(&str) -> bool) -> bool {
    enabled && is_set("ZEETERM_AGENT_HIDE_LOCAL")
}

/// 数据目录 tools 下的候选文件名（一键下载装的位置）。
#[cfg(windows)]
fn tools_candidate_names(spec: &AgentSpec, tools: &Path) -> Vec<PathBuf> {
    ["exe", "cmd", "bat", "com"]
        .iter()
        .map(|ext| tools.join(format!("{}.{}", spec.command, ext)))
        .collect()
}

/// 数据目录 tools 下的候选文件名：Unix 上没有扩展名，就是命令名本身。
#[cfg(unix)]
fn tools_candidate_names(spec: &AgentSpec, tools: &Path) -> Vec<PathBuf> {
    vec![tools.join(spec.command)]
}

/// 一个目录里的候选文件名（Unix：只有命令名本身）。
#[cfg(unix)]
fn runnable_names(spec: &AgentSpec, dir: &Path) -> Vec<PathBuf> {
    vec![dir.join(spec.command)]
}

/// 一个目录里，按扩展名优先级给出候选文件名。
///
/// 同一目录里同时有无扩展名的 shim（npm 的 POSIX 版）和 `.cmd` 时，**先用 `.cmd`**
/// ——裸 shim 在 Windows 上 `cmd /c` 跑不了。
#[cfg(windows)]
fn runnable_names(spec: &AgentSpec, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for ext in ["exe", "cmd", "bat", "com"] {
        out.push(dir.join(format!("{}.{}", spec.command, ext)));
    }
    out.push(dir.join(spec.command));
    out
}

/// 其他常见安装位置（按顺序）。
///
/// 三类：
/// 1. **包管理器问出来的真实全局目录**（`npm config get prefix` / `pnpm bin -g` /
///    `yarn global bin` / `bun pm bin -g`）——问不到时下面还有默认路径兜底；
/// 2. 各家默认目录（含 Node 版本管理器、scoop、chocolatey、winget）；
/// 3. 每个智能体自己的官方安装位置（[`AgentSpec::extra_bins`]）。
#[cfg(windows)]
fn known_dirs(spec: &AgentSpec, env: &EnvView) -> Vec<PathBuf> {
    let mut out = env.manager_dirs.clone();

    // npm 全局（默认 `%APPDATA%\npm`，prefix 改过的话上面那条已经覆盖）。
    if let Some(dir) = env.local_dir("APPDATA", "npm") {
        out.push(dir);
    }
    // pnpm：默认全局目录和受管理的 bin 目录。
    if let Some(dir) = env.local_dir("PNPM_HOME", "") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("LOCALAPPDATA", "pnpm") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("LOCALAPPDATA", "pnpm\\bin") {
        out.push(dir);
    }
    // yarn / bun 的全局目录。
    if let Some(dir) = env.local_dir("LOCALAPPDATA", "Yarn\\bin") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("BUN_INSTALL", "bin") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("USERPROFILE", ".bun\\bin") {
        out.push(dir);
    }

    // Node 版本管理器：nvm-windows 的当前版本（`NVM_SYMLINK` 指到它）、fnm 的别名
    // 目录、volta 的 bin。
    if let Some(dir) = env.local_dir("NVM_SYMLINK", "") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("NVM_HOME", "") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("FNM_DIR", "aliases\\default") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("APPDATA", "fnm\\aliases\\default") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("LOCALAPPDATA", "fnm\\aliases\\default") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("VOLTA_HOME", "bin") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("LOCALAPPDATA", "Volta\\bin") {
        out.push(dir);
    }

    // scoop（`SCOOP` 指到非默认目录时优先）和 chocolatey。
    if let Some(dir) = env.local_dir("SCOOP", "shims") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("USERPROFILE", "scoop\\shims") {
        out.push(dir);
    }
    if let Some(dir) = env.local_dir("ChocolateyInstall", "bin") {
        out.push(dir);
    }
    out.push(PathBuf::from("C:\\ProgramData\\chocolatey\\bin"));

    // winget：`Links` 里是指向真实 exe 的符号链接（`Packages\<包>\` 由
    // [`winget_package_exes`] 扫）。
    if let Some(dir) = env.local_dir("LOCALAPPDATA", "Microsoft\\WinGet\\Links") {
        out.push(dir);
    }

    // 官方安装脚本 / 独立安装包（每个智能体自己的位置）。
    for (var, sub) in spec.extra_bins {
        if let Some(dir) = env.local_dir(var, sub) {
            out.push(dir);
        }
    }

    out.retain(|dir| !dir.as_os_str().is_empty());
    out
}

/// Unix 上的其他常见安装位置（按顺序），分类和 Windows 那份一致：
/// 1. 包管理器问出来的真实全局目录（npm 是 `<prefix>/bin`）；
/// 2. 各家默认全局目录：npm 的 `~/.npm-global/bin`（官方文档推荐的免 sudo 前缀）和
///    `$NPM_CONFIG_PREFIX/bin`、pnpm、yarn、bun、volta；
/// 3. 每个智能体自己的官方安装位置（[`AgentSpec::unix_extra_bins`]）。
///
/// nvm / fnm 切 Node 版本是靠改 `PATH` 实现的，没有固定目录可猜，只认当前 `PATH`
/// 里有的（`PATH` 那一档已经覆盖）。
#[cfg(unix)]
fn known_dirs(spec: &AgentSpec, env: &EnvView) -> Vec<PathBuf> {
    let mut out = env.manager_dirs.clone();

    // npm：用户在环境里指了前缀、以及免 sudo 配置的惯用目录。
    out.extend(env.dir_of("NPM_CONFIG_PREFIX", "bin"));
    out.extend(env.home_dir(".npm-global/bin"));
    // pnpm：`PNPM_HOME` 本身就是全局 bin；默认在 `$XDG_DATA_HOME/pnpm`，没设是 `~/.local/share/pnpm`。
    out.extend(env.dir_of("PNPM_HOME", ""));
    out.extend(env.dir_of("XDG_DATA_HOME", "pnpm"));
    out.extend(env.home_dir(".local/share/pnpm"));
    // yarn（classic）/ bun / volta。
    out.extend(env.home_dir(".yarn/bin"));
    out.extend(env.dir_of("BUN_INSTALL", "bin"));
    out.extend(env.home_dir(".bun/bin"));
    out.extend(env.dir_of("VOLTA_HOME", "bin"));
    out.extend(env.home_dir(".volta/bin"));
    // macOS：Homebrew（Apple Silicon 在 /opt/homebrew，Intel 在 /usr/local）。从 Finder 启动时
    // PATH 里没有它们。
    #[cfg(target_os = "macos")]
    out.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);

    // 官方安装脚本 / 独立安装包（每个智能体自己的位置）。
    for (base, sub) in spec.unix_extra_bins {
        let dir = match base {
            UnixBase::Home => env.home_dir(sub),
            UnixBase::Env(name) => env.dir_of(name, sub),
        };
        out.extend(dir);
    }

    out.retain(|dir| !dir.as_os_str().is_empty());
    out
}

/// winget 装的包在 `%LOCALAPPDATA%\Microsoft\WinGet\Packages\<包>\` 下面，
/// 包名带版本和哈希（例如 `Anthropic.Claude_1.0.0_x64__8wekyb3d8bbwe` 这种样子），
/// 猜不出来，只能逐个包目录里找同名 exe（深度受限）。
#[cfg(windows)]
fn winget_package_exes(spec: &AgentSpec, env: &EnvView) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(root) = env.local_dir("LOCALAPPDATA", "Microsoft\\WinGet\\Packages") else {
        return out;
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return out;
    };
    let mut packages: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect();
    packages.sort();
    let name = format!("{}.exe", spec.command);
    for package in packages {
        if let Some(found) = find_named_file(&package, &name, 4) {
            out.push(found);
        }
    }
    out
}

/// 探测一个候选：先按需要拆包装脚本，再跑一次 `--version`。
async fn probe(
    spec: &AgentSpec,
    path: &Path,
    source: DiscoverySource,
    auto: bool,
) -> Result<AgentInstall, ProbeError> {
    // `.cmd` / `.bat` / `.ps1` 先拆出里面引用的真实 exe，直接启动 exe。
    let launch = resolve_launch_path(path);
    #[cfg(windows)]
    if is_powershell_shim(&launch) {
        // `.ps1` 不能当可执行文件启动（AI-3 第 5 节），拆不出真实 exe 就是不能用。
        return Err(ProbeError::Reject(
            "不能直接启动 .ps1 包装脚本，也没有从里面拆出真实可执行文件（换 .cmd 或 exe 的路径）"
                .to_string(),
        ));
    }
    // Unix：没有执行权限（或根本不是普通文件）的直接拒绝，比起让 spawn 报一个
    // "Permission denied" 更容易看懂，也不会去执行一个目录或数据文件。
    #[cfg(unix)]
    if !is_runnable_file(&launch) {
        return Err(ProbeError::Reject(
            "不是可执行文件（缺少执行权限，或者不是普通文件）".to_string(),
        ));
    }
    let version = probe_version(&launch).await?;
    let too_old = spec
        .minimum_version
        .map(|min| version_is_older(&version, min))
        .unwrap_or(false);
    Ok(AgentInstall {
        path: launch.display().to_string(),
        version,
        source,
        needs_shell: needs_shell(&launch),
        auto,
        too_old,
        skipped_older: None,
        skipped_unsupported: None,
    })
}

/// 包装脚本 / 链接里的真实可执行文件；拆不出来就用原路径（`.ps1` 由调用方拒绝）。
///
/// 三种拆法（R-2 第 2 节补齐后两种）：
/// 1. shim 里直接引用 exe（opencode 的 npm shim：`"%~dp0\node_modules\...\opencode.exe"`）——
///    参考 Netcatty `electron/bridges/ai/shellUtils.cjs` 的 `resolveWindowsShimToNativeExe`；
/// 2. shim 转发给 `node` + 包里的 `.js`（codex 的 npm shim 就是这样，`.ps1` / `.cmd` /
///    裸 shim 三种都指到 `node_modules\@openai\codex\bin\codex.js`）：顺着包目录找同名的
///    `codex.exe`（AI-3 第 5 节）；
/// 3. scoop 的 `.shim`（`<名字>.exe` 旁边的文本文件，里面 `path = 真 exe`）。
///
/// 最后再把符号链接解析到目标（winget 的 `Links\` 是指向真实 exe 的 reparse point，
/// bun 之类的全局 bin 也可能是链接）。
#[cfg(windows)]
pub fn resolve_launch_path(path: &Path) -> PathBuf {
    let wrapper = if is_wrapper(path) {
        resolve_shim_exe(path)
            .or_else(|| resolve_node_shim_exe(path))
            .unwrap_or_else(|| path.to_path_buf())
    } else {
        resolve_scoop_shim(path).unwrap_or_else(|| path.to_path_buf())
    };
    resolve_link_target(&wrapper)
}

/// scoop 的 shim：`<名字>.exe` 旁边放一个 `<名字>.shim`，里面写着真实 exe 的路径。
///
/// `.shim` 的格式（scoop 生成的 INI 风格）：
///
/// ```text
/// path = C:\Program Files\Some App\some-app.exe
/// args = --flag
/// ```
#[cfg(windows)]
fn resolve_scoop_shim(path: &Path) -> Option<PathBuf> {
    let is_exe = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if !is_exe {
        return None;
    }
    let shim = path.with_extension("shim");
    if !shim.is_file() {
        return None;
    }
    let text = crate::ai::agent::text::read_text_lossy(&shim)?;
    let target = parse_shim_path(&text)?;
    let target = PathBuf::from(target);
    target.is_file().then_some(target)
}

/// 从 `.shim` 的内容里取 `path = ...`（大小写不敏感，取第一个非空值）。
pub fn parse_shim_path(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let line = crate::ai::agent::text::strip_bom(line).trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("path") {
            continue;
        }
        let value = value.trim().trim_matches('"').trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// 把符号链接 / reparse point 解析到真实文件；解析不动（或就是它自己）就返回原路径。
///
/// `canonicalize` 在 Windows 上会给出 `\\?\C:\...` 这种 verbatim 前缀，去掉它，
/// 否则界面和日志里会多出四个字符（`\\?\UNC\server\share` 要还原成 `\\server\share`）。
fn resolve_link_target(path: &Path) -> PathBuf {
    let Ok(target) = std::fs::canonicalize(path) else {
        return path.to_path_buf();
    };
    if target == path {
        return path.to_path_buf();
    }
    simplify_verbatim(target)
}

/// 去掉 Windows 的 verbatim 前缀。
fn simplify_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

/// Unix：包装脚本 / 符号链接里的真实可执行文件。
///
/// 1. 先解析符号链接：npm 的全局 bin（`<前缀>/bin/codex`）是指向包内文件的链接，
///    Claude Code 的原生安装器放的 `~/.local/bin/claude` 也是链接；
/// 2. 落到的文件如果是 Node 脚本（第一行是 `#!/usr/bin/env node` 之类），再顺着包目录
///    找同名的原生二进制直接启动。理由见模块文档：桌面启动的应用 `PATH` 里常常没有 `node`，
///    而且少一层 node 外壳就少一个要转发信号的中间进程；
/// 3. 找不到原生二进制就老实用脚本本身（`node` 在 `PATH` 里时它是能跑的，不行由探测报出来）。
///
/// 查找的名字取"调用者给的路径的文件名"和"链接目标的文件名"各自去掉扩展名：
/// `bin/codex -> .../bin/codex.js` 两个都是 `codex`。
#[cfg(unix)]
pub fn resolve_launch_path(path: &Path) -> PathBuf {
    let target = resolve_link_target(path);
    if !is_node_script(&target) {
        return target;
    }
    let mut names: Vec<String> = Vec::new();
    for source in [path, target.as_path()] {
        if let Some(stem) = source.file_stem().and_then(|name| name.to_str()) {
            if !stem.is_empty() && !names.iter().any(|known| known == stem) {
                names.push(stem.to_string());
            }
        }
    }
    native_binary_for_node_script(&target, &names).unwrap_or(target)
}

/// 文件是不是"可运行的普通文件"：符号链接跟到目标上，普通文件，任何一个执行位（`0o111`）。
#[cfg(unix)]
pub fn is_runnable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// 文件开头是不是 `#!`。
#[cfg(unix)]
fn starts_with_shebang(path: &Path) -> bool {
    shebang_line(path).is_some()
}

/// 读出 `#!` 开头的第一行（没有 shebang、读不了都是 `None`）。
#[cfg(unix)]
fn shebang_line(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 256];
    let read = file.read(&mut head).ok()?;
    let head = &head[..read];
    if !head.starts_with(b"#!") {
        return None;
    }
    let line = head.split(|byte| *byte == b'\n').next().unwrap_or(&[]);
    Some(String::from_utf8_lossy(line).trim().to_string())
}

/// 是不是用 node 解释的脚本（`#!/usr/bin/env node`、`#!/usr/bin/node`、`nodejs` 都算）。
#[cfg(unix)]
fn is_node_script(path: &Path) -> bool {
    let Some(line) = shebang_line(path) else {
        return false;
    };
    line.split(|c: char| c.is_whitespace() || c == '/')
        .any(|part| part == "node" || part == "nodejs")
}

/// 从一个 Node 脚本出发，找它所在 npm 包里同名的原生二进制。
///
/// 两处找：包目录自己的整棵树（npm 把平台包装在包自己的 `node_modules/` 下，
/// codex 就是 `node_modules/@openai/codex-linux-x64/vendor/.../codex`），
/// 以及和包目录并排的、名字以 `<包名>-` 开头的兄弟目录（pnpm 的符号链接农场和
/// 被提升到同一层的布局）。
#[cfg(unix)]
fn native_binary_for_node_script(script: &Path, names: &[String]) -> Option<PathBuf> {
    let package_root = script
        .parent()?
        .ancestors()
        .take(5)
        .find(|dir| dir.join("package.json").is_file())?
        .to_path_buf();
    if let Some(found) = find_native_binary(&package_root, names, script) {
        return Some(found);
    }
    let parent = package_root.parent()?;
    let prefix = format!("{}-", package_root.file_name()?.to_str()?);
    let mut siblings: Vec<PathBuf> = std::fs::read_dir(parent)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    siblings.sort();
    siblings
        .iter()
        .find_map(|sibling| find_native_binary(sibling, names, script))
}

/// 一次查找最多看多少个目录项（包树里什么都可能有，别被一个巨大的目录拖住）。
#[cfg(unix)]
const NATIVE_SEARCH_MAX_ENTRIES: usize = 5000;

/// 在目录树里找名字等于 `names` 之一、可执行、不是脚本（不以 `#!` 开头）的文件。
///
/// 广度优先、深度 ≤ 8、同一层按名字排序，所以结果稳定；读不动的目录跳过继续找。
#[cfg(unix)]
fn find_native_binary(root: &Path, names: &[String], skip: &Path) -> Option<PathBuf> {
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0usize)]);
    let mut seen = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = read
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        seen += entries.len();
        if seen > NATIVE_SEARCH_MAX_ENTRIES {
            return None;
        }
        for entry in &entries {
            let wanted = entry
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| names.iter().any(|known| known == name));
            if wanted && entry != skip && is_runnable_file(entry) && !starts_with_shebang(entry) {
                return Some(entry.clone());
            }
        }
        if depth < 8 {
            for entry in entries {
                if entry.is_dir() {
                    queue.push_back((entry, depth + 1));
                }
            }
        }
    }
    None
}

#[cfg(windows)]
fn resolve_shim_exe(path: &Path) -> Option<PathBuf> {
    let contents = crate::ai::agent::text::read_text_lossy(path)?;
    let dir = path.parent()?;
    for relative in extract_dp0_exe_refs(&contents) {
        // `%~dp0` 后面常跟 `\..\node_modules\...`：把 / 和 \ 都当分隔符拼。
        let normalized = relative.replace('/', "\\");
        let candidate = dir.join(normalized.trim_start_matches('\\'));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 包装脚本里指向真实 exe 的两处 `%~dp0` 变体。
///
/// - 老式 npm shim 直接写 `"%~dp0\node_modules\...\opencode.exe"`；
/// - 新式 shim 先 `SET dp0=%~dp0` 再用 `"%dp0%\node_modules\...`（这里跟着处理
///   `%dp0%`，两者都指向脚本所在目录）。
const DP0_NEEDLES: [&str; 2] = ["%~dp0", "%dp0%"];

/// 从包装脚本内容里抽出指向真实 exe 的引用（大小写不敏感）。
pub fn extract_dp0_exe_refs(contents: &str) -> Vec<String> {
    let mut out = Vec::new();
    for needle in DP0_NEEDLES {
        extract_refs_for(contents, needle, &mut out);
    }
    out
}

fn extract_refs_for(contents: &str, needle: &str, out: &mut Vec<String>) {
    let bytes = contents.as_bytes();
    let needle_bytes = needle.as_bytes();
    let mut i = 0;
    while i + needle_bytes.len() <= bytes.len() {
        // 按字节比较（needle 是 ASCII）。不能用 `contents[i..].is_char_boundary(...)`
        // 那种写法：i 每次加 1，会落到多字节字符（脚本里的中文注释）中间，切 `str`
        // 直接 panic；字节全等的匹配天然落在字符边界上。
        if bytes[i..i + needle_bytes.len()].eq_ignore_ascii_case(needle_bytes) {
            // 从 needle 之后走到下一个引号，中间必须在同一行内。
            let rest = &contents[i + needle_bytes.len()..];
            let end = rest.find('"').unwrap_or(rest.len());
            let frag = &rest[..end];
            if !frag.contains('\n') && frag.to_ascii_lowercase().ends_with(".exe") {
                out.push(frag.to_string());
            }
            i += needle_bytes.len() + end;
        } else {
            i += 1;
        }
    }
}
pub fn needs_shell(path: &Path) -> bool {
    // 只有 Windows 的批处理脚本才要经 cmd.exe；Unix 上 `.cmd` 只是个普通文件名。
    cfg!(windows)
        && matches!(
            path.extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("cmd") | Some("bat")
        )
}

/// 需要拆包装的脚本（`.cmd` / `.bat` 能经 `cmd /c` 跑，`.ps1` 不能直接启动）。
#[cfg(windows)]
fn is_wrapper(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("cmd") | Some("bat") | Some("ps1")
    )
}

/// 是不是 PowerShell 脚本（拆不出真实 exe 就不能用）。
#[cfg(windows)]
fn is_powershell_shim(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("ps1")
    )
}

/// shim 转发给 `node <脚本>` 时，从内容里抽出 `node_modules\...\x.js` 的引用。
///
/// 三种 shim 写法都指向同一个脚本：
/// - `.cmd`：`"%dp0%\node_modules\@openai\codex\bin\codex.js"`；
/// - `.ps1`：`"$basedir/node_modules/@openai/codex/bin/codex.js"`；
/// - 裸 shim（POSIX）：`... "$basedir/node_modules/@openai/codex/bin/codex.js"`。
///
/// 只按 `node_modules` 这个锚点截到下一个引号 / 空白，前后缀怎么写都不影响。
pub fn extract_node_script_ref(contents: &str) -> Option<String> {
    let lower = contents.to_ascii_lowercase();
    let at = lower.find("node_modules")?;
    let rest = &contents[at..];
    let end = rest
        .find(['"', '\'', '\n', '\r', ' '])
        .unwrap_or(rest.len());
    let frag = rest[..end].trim();
    if frag.to_ascii_lowercase().ends_with(".js") {
        Some(frag.to_string())
    } else {
        None
    }
}

/// 顺着 node 包装脚本找到包里的真实 exe：包根下按名字找 `<命令>.exe`。
#[cfg(windows)]
fn resolve_node_shim_exe(path: &Path) -> Option<PathBuf> {
    let contents = std::fs::read_to_string(path).ok()?;
    let dir = path.parent()?;
    let script = extract_node_script_ref(&contents)?;
    let script_path = dir.join(script.replace('/', "\\").trim_start_matches('\\'));
    if !script_path.is_file() {
        return None;
    }
    // `...\@openai\codex\bin\codex.js`：`bin` 的上一级就是包根。
    let package_root = script_path.parent()?.parent()?;
    let exe_name = format!("{}.exe", path.file_stem()?.to_str()?.to_ascii_lowercase());
    find_named_file(package_root, &exe_name, 8)
}

/// 在目录树里找同名文件（深度受限、按名字排序保证结果稳定）。
///
/// 读不动的子目录**跳过继续找**：winget 的包目录和用户自己的安装目录里什么都有
/// （没权限的、正在被别的程序占着的），一个读不动不能把整次查找废掉。
#[cfg(windows)]
fn find_named_file(root: &Path, name: &str, max_depth: usize) -> Option<PathBuf> {
    let mut queue = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = queue.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = read
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for entry in &entries {
            let file_name = entry
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if file_name == name && entry.is_file() {
                return Some(entry.clone());
            }
        }
        if depth >= max_depth {
            continue;
        }
        for entry in entries {
            if entry.is_dir() {
                queue.push((entry, depth + 1));
            }
        }
    }
    None
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("启动失败：{0}")]
    Spawn(String),
    #[error("版本探测超时")]
    Timeout,
    #[error("退出码异常：{0}")]
    Exit(String),
    #[error("拿不到版本号")]
    NoVersion,
    /// 路径存在但不能用（例如拆不出真实 exe 的 `.ps1`）。
    #[error("{0}")]
    Reject(String),
}

/// 跑一次 `--version`，返回版本号文本。
pub async fn probe_version(path: &Path) -> Result<String, ProbeError> {
    let mut cmd = build_command(path);
    cmd.arg("--version");
    hide_console(&mut cmd);

    // 超时会终止整棵进程树并回收，输出各封顶 64 KiB（见 `short_probe`）。
    let output = match super::short_probe::run(cmd, PROBE_TIMEOUT).await {
        Ok(output) => output,
        Err(super::short_probe::RunError::Spawn(err) | super::short_probe::RunError::Wait(err)) => {
            return Err(ProbeError::Spawn(err.to_string()))
        }
        Err(super::short_probe::RunError::Timeout) => return Err(ProbeError::Timeout),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let detail = first_meaningful_line(&stderr)
            .or_else(|| first_meaningful_line(&stdout))
            .unwrap_or_else(|| format!("退出码 {}", output.status.code().unwrap_or(-1)));
        return Err(ProbeError::Exit(detail));
    }

    first_meaningful_line(&stdout)
        .or_else(|| first_meaningful_line(&stderr))
        .ok_or(ProbeError::NoVersion)
}

/// 按路径组装命令。`.cmd` / `.bat`（没能拆出真实 exe 的包装脚本）也直接交给标准库启动。
///
/// 为什么不再自己拼 `cmd /c <脚本> 参数…`（K05）：那样程序名是 `cmd.exe`，标准库按
/// 普通 exe 的规则给参数加引号，而 cmd.exe 不认这套规则，参数里的 `&` `|` `%VAR%`
/// 会被 cmd 当成命令语法解释。标准库发现程序本身是批处理脚本时会改用 cmd 专用的转义
/// （Rust 1.77 起，CVE-2024-24576 的修复），转义不了的参数直接拒绝启动，而不是冒险。
pub fn build_command(path: &Path) -> tokio::process::Command {
    // 发行版是 GUI 子系统：不隐藏的话每启动一个智能体就弹一个控制台窗口。
    let mut cmd = tokio::process::Command::new(path);
    hide_console(&mut cmd);
    // Unix：自成进程组（结束时整组一起杀）并在 ZeeTerm 被强杀时跟着走，见 `process.rs`。
    #[cfg(unix)]
    super::process::isolate_process_group(&mut cmd);
    // macOS：npm / nvm 装的智能体是 `#!/usr/bin/env node` 脚本，GUI 进程的 PATH 里没有 node。
    #[cfg(target_os = "macos")]
    cmd.env("PATH", agent_path());
    cmd
}

/// 给智能体探测和启动用的 PATH（macOS）。第一次调用时取一次，之后缓存到进程结束。
///
/// 为什么：从 Finder / Dock 启动的程序，PATH 只有 `/usr/bin:/bin:/usr/sbin:/sbin` 这类系统目录，
/// Homebrew、npm、nvm 装的东西都不在里面。照 VS Code / Zed 的做法问一次登录 shell 的 PATH，和当前
/// PATH 合并；问不到（超时、shell 不可用）时退回到当前 PATH 加几个常见目录（存在才加）。
#[cfg(target_os = "macos")]
pub fn agent_path() -> &'static std::ffi::OsString {
    static PATH: OnceLock<std::ffi::OsString> = OnceLock::new();
    PATH.get_or_init(|| {
        let current = std::env::var_os("PATH").unwrap_or_default();
        let login = query_login_shell_path(&login_shell(), LOGIN_PATH_TIMEOUT);
        let fallbacks = if login.is_some() {
            Vec::new()
        } else {
            tracing::info!("没取到登录 shell 的 PATH，改用当前 PATH 加常见目录");
            let home = std::env::home_dir().filter(|home| home.is_absolute());
            fallback_path_dirs(home.as_deref(), std::env::var_os("NVM_BIN").as_deref())
        };
        merge_path(login.as_deref(), &current, &fallbacks)
    })
}

/// 启动时在后台把 [`agent_path`] 先算好：登录 shell 可能要跑几百毫秒，别让第一次探测智能体等它。
/// 其他平台什么也不做。
pub fn warm_up_agent_path() {
    #[cfg(target_os = "macos")]
    {
        let spawned = std::thread::Builder::new()
            .name("zeeterm-agent-path".to_owned())
            .spawn(|| {
                let _ = agent_path();
            });
        if let Err(err) = spawned {
            tracing::warn!(%err, "启动 PATH 预取线程失败");
        }
    }
}

/// 登录 shell 最多等多久（有的用户 `.zprofile` 里会初始化 conda / nvm，慢一点也正常）。
#[cfg(target_os = "macos")]
const LOGIN_PATH_TIMEOUT: Duration = Duration::from_secs(5);

/// 用户的登录 shell：`$SHELL` 是绝对路径且是文件才用，否则用系统默认的 zsh。
#[cfg(target_os = "macos")]
fn login_shell() -> PathBuf {
    std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|shell| shell.is_absolute() && shell.is_file())
        .unwrap_or_else(|| PathBuf::from("/bin/zsh"))
}

/// 登录 shell 输出里包住 PATH 的标记：`.zprofile` 之类往标准输出打印的东西不会混进来。
#[cfg(any(target_os = "macos", all(test, unix)))]
const PATH_BEGIN: &str = "__ZEETERM_PATH_BEGIN__";
#[cfg(any(target_os = "macos", all(test, unix)))]
const PATH_END: &str = "__ZEETERM_PATH_END__";

/// 跑一次 `<shell> -l -c 'printf ...'` 取登录 shell 的 PATH。超时、退出码非 0、没有标记都算取不到。
///
/// 不加 `-i`：交互式初始化可能等终端输入、改终端模式；标准输入给空，超时就杀掉。
#[cfg(any(target_os = "macos", all(test, unix)))]
fn query_login_shell_path(shell: &Path, timeout: Duration) -> Option<String> {
    use std::io::Read as _;
    use std::os::unix::process::CommandExt as _;

    let script = format!("printf '%s%s%s' '{PATH_BEGIN}' \"$PATH\" '{PATH_END}'");
    let mut command = std::process::Command::new(shell);
    command
        .args(["-l", "-c", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        // 自成进程组：超时时连它在 profile 里拉起的子进程一起结束（它们拿着输出管道，不结束就读不完）。
        .process_group(0);
    // 非 Windows 上是空操作；留着是为了让「子进程都隐藏控制台窗口」的守卫一视同仁。
    let mut child = crate::process_util::hide_console(&mut command)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // 读在另一个线程里，这里按超时等退出。
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        let _ = sender.send(out);
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                if let Ok(pid) = i32::try_from(child.id()) {
                    // SAFETY: 负 PID 指向上面 `process_group(0)` 给这个子进程新建的组，子进程还没被回收，
                    // 组号不会被别人重用；SIGKILL 只发给这个组。
                    unsafe {
                        libc::kill(-pid, libc::SIGKILL);
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // 正常退出后输出很快读完；还有后台进程拿着管道的话也不久等。
    let out = receiver.recv_timeout(Duration::from_secs(1)).ok()?;
    if !status.success() {
        return None;
    }
    extract_marked_path(&String::from_utf8_lossy(&out))
}

/// 从登录 shell 的输出里取出两个标记之间的 PATH；空的也算没有。
#[cfg(any(target_os = "macos", all(test, unix)))]
fn extract_marked_path(output: &str) -> Option<String> {
    let start = output.find(PATH_BEGIN)? + PATH_BEGIN.len();
    let rest = &output[start..];
    let end = rest.find(PATH_END)?;
    let path = rest[..end].trim();
    (!path.is_empty()).then(|| path.to_owned())
}

/// 取不到登录 shell 的 PATH 时补的常见目录（只加存在的）：Homebrew（Apple Silicon / Intel）、
/// `~/.local/bin`、npm 免 sudo 前缀 `~/.npm-global/bin`、nvm 当前版本的 bin。
#[cfg(any(target_os = "macos", all(test, unix)))]
fn fallback_path_dirs(home: Option<&Path>, nvm_bin: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(home) = home {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".npm-global").join("bin"));
    }
    match nvm_bin.map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        Some(dir) => dirs.push(dir),
        None => dirs.extend(home.and_then(nvm_default_bin)),
    }
    dirs.retain(|dir| dir.is_dir());
    dirs
}

/// nvm 的默认版本（`~/.nvm/alias/default` 里写的版本前缀，如 `22`、`v20.11.0`）对应的 bin 目录。
/// 写的是 `node`、`lts/*` 这类别名或读不到时，取装着的最高版本。
#[cfg(any(target_os = "macos", all(test, unix)))]
fn nvm_default_bin(home: &Path) -> Option<PathBuf> {
    let nvm = home.join(".nvm");
    let alias = std::fs::read_to_string(nvm.join("alias").join("default")).unwrap_or_default();
    let alias = alias.trim().trim_start_matches('v').to_owned();
    let pinned = alias.starts_with(|c: char| c.is_ascii_digit());
    let mut versions: Vec<(Vec<u64>, PathBuf)> =
        std::fs::read_dir(nvm.join("versions").join("node"))
            .ok()?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let bare = name.trim_start_matches('v');
                let numbers = bare
                    .split('.')
                    .map(|part| part.parse::<u64>().ok())
                    .collect::<Option<Vec<_>>>()?;
                let wanted = !pinned || bare == alias || bare.starts_with(&format!("{alias}."));
                wanted.then(|| (numbers, entry.path().join("bin")))
            })
            .collect();
    versions.sort();
    versions.pop().map(|(_, bin)| bin)
}

/// 合并 PATH：登录 shell 的在前，然后当前 PATH，再是补的目录；只留绝对路径，去重保序。
#[cfg(any(target_os = "macos", all(test, unix)))]
fn merge_path(
    login: Option<&str>,
    current: &std::ffi::OsStr,
    extra: &[PathBuf],
) -> std::ffi::OsString {
    let mut seen: Vec<PathBuf> = Vec::new();
    let login = std::ffi::OsStr::new(login.unwrap_or_default());
    for dir in std::env::split_paths(login)
        .chain(std::env::split_paths(current))
        .chain(extra.iter().cloned())
    {
        if dir.is_absolute() && !seen.contains(&dir) {
            seen.push(dir);
        }
    }
    std::env::join_paths(seen).unwrap_or_else(|_| current.to_owned())
}

/// 不给子进程弹控制台窗口。
pub fn hide_console(cmd: &mut tokio::process::Command) {
    crate::process_util::hide_console_async(cmd);
}

/// 版本号是否低于最低要求。
///
/// 版本文本可能带前缀噪声（`opencode 1.19.0`），取里面第一个 `x.y.z` 比。
pub fn version_is_older(version: &str, minimum: (u64, u64, u64)) -> bool {
    match parse_version(version) {
        Some(found) => found < minimum,
        // 解析不出当不旧：宁可少提示，别把能用的版本拦下来。
        None => false,
    }
}

/// 从文本里抽出第一个 `x.y.z`。
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            let token = &text[start..i];
            let parts: Vec<&str> = token.split('.').collect();
            if parts.len() >= 2 {
                let major = parts[0].parse().ok()?;
                let minor = parts[1].parse().ok()?;
                let patch = parts.get(2).and_then(|p| p.parse().ok()).unwrap_or(0);
                return Some((major, minor, patch));
            }
        } else {
            i += 1;
        }
    }
    None
}

fn first_meaningful_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

// 外层只写 `cfg(test)`：clippy 靠它认出测试代码、放行 unwrap / expect；平台门控放在里面一层的子模块上。
#[cfg(test)]
mod tests {
    #[cfg(windows)]
    mod windows {
        use super::super::*;
        use std::fs;

        #[test]
        fn hide_local_hook_is_inert_when_disabled() {
            // release 配置：开关关着时，哪怕环境变量「已设置」也不生效，连读取闭包都不调用。
            let mut asked = false;
            assert!(!hide_local_with(false, |_| {
                asked = true;
                true
            }));
            assert!(!asked, "关闭时不应该去读环境变量");
            // debug 配置：按变量是否设置。
            assert!(hide_local_with(true, |name| name == "ZEETERM_AGENT_HIDE_LOCAL"));
            assert!(!hide_local_with(true, |_| false));
        }

        /// 造一个假安装布局用的根目录。
        ///
        /// 路径里**故意带空格和中文**（R-2 第 2 节：别人的用户名可能就是这样，
        /// `C:\Users\张 三\...`），所有布局用例都建在它下面。
        fn layout_root(name: &str) -> crate::test_util::TestDir {
            crate::test_util::TestDir::new(&format!("zeeterm 发现测试 {name}"))
        }

        /// 比较规范化之后的路径：程序解析出来的是长路径，测试里的目录可能是 8.3 短路径。
        fn assert_same_path(actual: &Path, expected: &Path) {
            assert!(
                crate::pathnorm::same_path(actual, expected),
                "路径不是同一个位置：
  实际 {}
  期望 {}",
                actual.display(),
                expected.display()
            );
        }

        /// 这个目录的 8.3 短路径写法（GitHub 的 Windows 机器上 `%TEMP%` 就是这样）。
        /// 卷上没有 8.3 短名字时退回原路径并打印原因。
        fn short_form(dir: &Path) -> PathBuf {
            #[cfg(windows)]
            if let Some(short) = crate::pathnorm::short_path(dir) {
                return short;
            }
            eprintln!("注意：这个卷上没有 8.3 短名字，用原路径代替短路径写法");
            dir.to_path_buf()
        }

        /// npm 风格的全局安装：`<dir>\<命令>.cmd` 里 `%~dp0` 指向包里的真 exe。
        fn npm_layout(dir: &Path, command: &str) -> PathBuf {
            let bin = dir
                .join("node_modules")
                .join(format!("{command}-package"))
                .join("bin");
            fs::create_dir_all(&bin).unwrap();
            let exe = bin.join(format!("{command}.exe"));
            fs::write(&exe, b"fake exe").unwrap();
            fs::write(
                dir.join(format!("{command}.cmd")),
                format!(
                "@ECHO off\r\n\"%~dp0\\node_modules\\{command}-package\\bin\\{command}.exe\" %*\r\n"
            ),
            )
            .unwrap();
            exe
        }

        /// 一个直接放的 exe（scoop / chocolatey / 官方安装包那种布局）。
        fn plain_exe(dir: &Path, command: &str) -> PathBuf {
            fs::create_dir_all(dir).unwrap();
            let exe = dir.join(format!("{command}.exe"));
            fs::write(&exe, b"fake exe").unwrap();
            exe
        }

        /// 自动发现的候选路径（字符串形式，方便断言）。
        fn candidates(spec: &AgentSpec, data_dir: &Path, env: &EnvView) -> Vec<String> {
            auto_candidates(spec, data_dir, env)
                .iter()
                .map(|candidate| candidate.path.display().to_string())
                .collect()
        }

        /// 把测试里的 `(&str, String)` 变量表转成 [`EnvView::fake`] 要的形状。
        fn env_pairs<'a>(vars: &'a [(&'a str, String)]) -> Vec<(&'a str, &'a str)> {
            vars.iter()
                .map(|(key, value)| (*key, value.as_str()))
                .collect()
        }

        /// 2026-11-11 审查：Windows 分支没过滤 PATH 的空项 / 相对项，工作目录里名叫
        /// `claude.cmd` / `codex.exe` 的文件会被当成智能体去执行。
        #[test]
        fn empty_and_relative_path_entries_are_ignored_on_windows_too() {
            let root = layout_root("relative-path-win");
            let good = root.join("绝对 bin");
            // 空项、相对项、`.`、不带盘符的根路径、只带盘符的相对写法，外加一个正常的绝对目录
            let path_value = format!(
                ";;relative\\bin;.;\\rooted\\bin;C:drive-relative;{}",
                good.display()
            );
            let vars = [("PATH", path_value)];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let found: Vec<PathBuf> = auto_candidates(&OPENCODE, &root.join("data"), &env)
                .into_iter()
                .filter(|candidate| candidate.source == DiscoverySource::Path)
                .map(|candidate| candidate.path)
                .collect();
            assert!(
                found.iter().any(|path| path.starts_with(&good)),
                "正常的绝对目录要照常找：{found:?}"
            );
            assert!(
                found.iter().all(|path| path.is_absolute()),
                "PATH 里的空项 / 相对项不能产生候选：{found:?}"
            );
        }

        /// 非 UTF-8 的环境变量不能让快照 panic，整项跳过。
        #[test]
        fn non_utf8_environment_variables_are_skipped_not_fatal() {
            use std::ffi::OsString;
            use std::os::windows::ffi::OsStringExt;
            // 落单的代理项（0xD800）不是合法 UTF-16，转不成 UTF-8
            let bad = OsString::from_wide(&[0x61, 0xD800]);
            let vars = vec![
                (OsString::from("path"), OsString::from("C:\\bin")),
                (OsString::from("BAD_VALUE"), bad.clone()),
                (bad, OsString::from("x")),
            ];
            assert_eq!(
                vars_from_os(vars.into_iter()),
                vec![("PATH".to_owned(), "C:\\bin".to_owned())]
            );
        }

        #[test]
        fn tools_dir_layout() {
            let dir = tools_dir(Path::new("C:\\data"), &OPENCODE);
            assert_eq!(dir, PathBuf::from("C:\\data\\tools\\opencode"));
        }

        #[test]
        fn shell_wrappers_are_detected() {
            assert!(needs_shell(Path::new("C:\\npm\\opencode.cmd")));
            assert!(needs_shell(Path::new("C:\\npm\\opencode.BAT")));
            assert!(!needs_shell(Path::new("C:\\bin\\opencode.exe")));
        }

        /// 包管理器：npm / pnpm / yarn / bun 的全局目录都要能找到。
        ///
        /// npm 的真实全局目录**问命令**（`npm config get prefix`）拿到，所以这里既
        /// 验证"问到的目录"进候选，也验证各家默认目录兜底。`%APPDATA%\npm` 那种是
        /// 常见情况，pnpm / yarn / bun 的默认位置各家不同。
        #[test]
        fn package_manager_global_dirs_are_all_candidates() {
            let root = layout_root("managers");
            let spec = &OPENCODE;
            let appdata = root.join("AppData\\Roaming");
            let local = root.join("AppData\\Local");
            let home = root.join("Users\\张 三");

            // ① 问命令要来的全局目录（npm 改过 prefix 的情况）：npm 是 shim 布局。
            let queried = root.join("D 盘\\自定义 npm 前缀");
            npm_layout(&queried, "opencode");
            // ② npm 的默认位置。
            npm_layout(&appdata.join("npm"), "opencode");
            // ③ pnpm（含受管理的 bin）、yarn、bun、`PNPM_HOME`：直接放 exe。
            let direct_dirs = [
                local.join("pnpm"),
                local.join("pnpm\\bin"),
                local.join("Yarn\\bin"),
                home.join(".bun\\bin"),
                root.join("pnpm 主目录"),
            ];
            let mut expected = vec![
                queried.join("opencode.cmd"),
                appdata.join("npm").join("opencode.cmd"),
            ];
            for dir in &direct_dirs {
                expected.push(plain_exe(dir, "opencode"));
            }

            let vars = [
                ("APPDATA", appdata.display().to_string()),
                ("LOCALAPPDATA", local.display().to_string()),
                ("USERPROFILE", home.display().to_string()),
                ("PNPM_HOME", root.join("pnpm 主目录").display().to_string()),
            ];
            let queried_text = queried.display().to_string();
            let env = EnvView::fake(&env_pairs(&vars), &[queried_text.as_str()]);

            let found = candidates(spec, &root.join("数据 目录"), &env);
            for path in &expected {
                let text = path.display().to_string();
                assert!(found.contains(&text), "候选里没有 {text}");
            }
        }

        /// Node 版本管理器：nvm-windows（`NVM_SYMLINK`）/ fnm（别名目录）/ volta。
        #[test]
        fn node_version_manager_dirs_are_candidates() {
            let root = layout_root("node-managers");
            let spec = &CLAUDE;
            let appdata = root.join("AppData\\Roaming");

            let nvm = root.join("nvm 软链接");
            let fnm = appdata.join("fnm\\aliases\\default");
            npm_layout(&nvm, "claude");
            npm_layout(&fnm, "claude");
            let volta = root.join("volta 家目录\\bin");
            let volta_exe = plain_exe(&volta, "claude");

            let vars = [
                ("NVM_SYMLINK", nvm.display().to_string()),
                ("APPDATA", appdata.display().to_string()),
                (
                    "VOLTA_HOME",
                    root.join("volta 家目录").display().to_string(),
                ),
                (
                    "USERPROFILE",
                    root.join("Users\\张 三").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let found = candidates(spec, &root.join("数据 目录"), &env);
            for path in [nvm.join("claude.cmd"), fnm.join("claude.cmd"), volta_exe] {
                let text = path.display().to_string();
                assert!(found.contains(&text), "候选里没有 {text}");
            }
        }

        /// winget（Links + Packages）/ scoop（SCOOP 指到别处 + `.shim`）/ chocolatey。
        #[test]
        fn winget_scoop_and_chocolatey_layouts_are_candidates() {
            let guard = layout_root("windows-managers-a-rather-long-name");
            let root = short_form(&guard);
            let spec = &CODEX;
            let local = root.join("AppData\\Local");

            let links = local.join("Microsoft\\WinGet\\Links");
            let link_exe = plain_exe(&links, "codex");
            let package_dir =
                local.join("Microsoft\\WinGet\\Packages\\OpenAI.Codex_1.0.0_x64__abc123\\bin");
            let package_exe = plain_exe(&package_dir, "codex");

            let scoop_shims = root.join("SCOOP 自定义\\shims");
            let real_dir = root.join("SCOOP 自定义\\apps\\codex\\current\\bin");
            let real_exe = plain_exe(&real_dir, "codex");
            fs::create_dir_all(&scoop_shims).unwrap();
            fs::write(
                scoop_shims.join("codex.shim"),
                format!("path = {}\r\nargs = --flag\r\n", real_exe.display()),
            )
            .unwrap();
            fs::write(scoop_shims.join("codex.exe"), b"shim launcher").unwrap();

            let choco = root.join("ProgramData\\chocolatey\\bin");
            let choco_exe = plain_exe(&choco, "codex");

            let vars = [
                ("LOCALAPPDATA", local.display().to_string()),
                ("SCOOP", root.join("SCOOP 自定义").display().to_string()),
                (
                    "ChocolateyInstall",
                    root.join("ProgramData\\chocolatey").display().to_string(),
                ),
                (
                    "USERPROFILE",
                    root.join("Users\\张 三").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let found = candidates(spec, &root.join("数据 目录"), &env);
            for exe in [&link_exe, &package_exe, &choco_exe] {
                let text = exe.display().to_string();
                assert!(found.contains(&text), "候选里没有 {text}");
            }
            // scoop：先看到的是 shim 启动器，解析后要落到真实 exe。
            assert!(found
                .iter()
                .any(|path| path == &scoop_shims.join("codex.exe").display().to_string()));
            assert_same_path(
                &resolve_launch_path(&scoop_shims.join("codex.exe")),
                &real_exe,
            );
        }

        /// 官方安装脚本 / 独立安装包：opencode / Claude Code / codex 三家各自的位置。
        #[test]
        fn official_installer_dirs_are_candidates() {
            let root = layout_root("official");
            let local = root.join("AppData\\Local");
            let home = root.join("Users\\张 三");

            let opencode_exe = plain_exe(&home.join(".opencode\\bin"), "opencode");
            let claude_exe = plain_exe(&home.join(".local\\bin"), "claude");
            let codex_default = plain_exe(&local.join("Programs\\OpenAI\\Codex\\bin"), "codex");
            let codex_custom_dir = root.join("另装 的 Codex 目录");
            let codex_custom = plain_exe(&codex_custom_dir, "codex");

            let vars = [
                ("USERPROFILE", home.display().to_string()),
                ("LOCALAPPDATA", local.display().to_string()),
                ("CODEX_INSTALL_DIR", codex_custom_dir.display().to_string()),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let data_dir = root.join("数据 目录");

            for (spec, exe) in [
                (&OPENCODE, &opencode_exe),
                (&CLAUDE, &claude_exe),
                (&CODEX, &codex_default),
                (&CODEX, &codex_custom),
            ] {
                let text = exe.display().to_string();
                let found = candidates(spec, &data_dir, &env);
                assert!(found.contains(&text), "候选里没有 {text}");
            }
        }

        /// K05：`.cmd` 包装脚本的参数里有 cmd 的元字符时，原样传给脚本，不能被当成命令执行。
        #[cfg(windows)]
        #[tokio::test]
        async fn batch_wrapper_arguments_are_not_interpreted_by_cmd() {
            let root = layout_root("batch-args");
            let dir = root.join("带 空格 的目录");
            fs::create_dir_all(&dir).unwrap();
            let shim = dir.join("agent.cmd");
            // 和 npm 的包装脚本一样用 %* 原样转交参数（保留引号）；被注入的话会多出一行
            // INJECTED。脚本自己怎么用参数（比如 %~1 去掉引号再拼命令）不归启动方管。
            fs::write(&shim, "@ECHO off\r\necho ARG=[%*]\r\n").unwrap();
            // 引号先把 MSVC 式转义（\"）的引号区间提前闭合，后面的 & 就落到引号外面了
            let payload = "x\" & echo INJECTED & rem \"";
            let mut cmd = build_command(&shim);
            cmd.arg(payload)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            // 标准库对转义不了的参数会拒绝启动：那也算安全
            if let Ok(child) = cmd.spawn() {
                let output = child.wait_with_output().await.unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    !stdout.lines().any(|line| line.trim() == "INJECTED"),
                    "参数里的 & 被 cmd 当成了命令分隔符：{stdout}"
                );
                assert!(stdout.contains("ARG=["), "脚本应该照常运行：{stdout}");
            }
        }

        /// 探测：`.cmd` 包装脚本（真实可运行）→ 版本和"版本过低"的判定。
        #[tokio::test]
        async fn probe_reads_version_from_a_fake_install() {
            let root = layout_root("probe");
            let dir = root.join("npm 全局 目录");
            fs::create_dir_all(&dir).unwrap();

            let shim = dir.join("opencode.cmd");
            fs::write(&shim, "@ECHO off\r\necho opencode 1.19.1\r\n").unwrap();
            let install = probe(&OPENCODE, &shim, DiscoverySource::Path, true)
                .await
                .expect("要探到版本");
            assert_eq!(install.version, "opencode 1.19.1");
            assert!(!install.too_old);
            assert!(install.needs_shell, ".cmd 要经 cmd.exe 启动");
            assert!(install.auto);

            // 老版本：标版本过低（不拦，只提示）。
            fs::write(&shim, "@ECHO off\r\necho 1.17.3\r\n").unwrap();
            let install = probe(&OPENCODE, &shim, DiscoverySource::Path, true)
                .await
                .expect("要探到版本");
            assert!(install.too_old, "1.17.3 低于 1.19.0");

            // 报错退出：探不通（发现流程里跳过它继续找下一个候选）。
            fs::write(&shim, "@ECHO off\r\nexit /b 3\r\n").unwrap();
            assert!(probe(&OPENCODE, &shim, DiscoverySource::Path, true)
                .await
                .is_err());
        }

        #[tokio::test]
        async fn probe_missing_path_reports_not_found() {
            let err = probe_path(&OPENCODE, Path::new("C:\\不存在的目录\\opencode.exe")).await;
            assert!(err.unwrap_err().contains("不存在"));
        }

        #[tokio::test]
        async fn manual_mode_with_bad_path_errors_and_does_not_fall_back() {
            let tmp = crate::test_util::TestDir::new("discovery-test-bad");
            let err = discover(&OPENCODE, Some("C:\\不存在的\\opencode.exe"), &tmp)
                .await
                .expect_err("手动指定坏了要报出来");
            assert!(err.contains("手动指定"));
        }

        #[tokio::test]
        async fn auto_mode_with_blank_setting_does_not_error() {
            // 设置里是空白：跳过设置、走自动。找到找不到都行（本机 PATH 上可能有 opencode）。
            let tmp = crate::test_util::TestDir::new("discovery-test-none");
            let found = discover(&OPENCODE, Some("   "), &tmp)
                .await
                .expect("空白设置不算错误");
            drop(found);
        }

        /// 造一个能跑 `--version` 的假安装：`.cmd` 里 echo 一个版本号。
        fn versioned_cmd(dir: &Path, command: &str, version: &str) -> PathBuf {
            fs::create_dir_all(dir).unwrap();
            let path = dir.join(format!("{command}.cmd"));
            fs::write(&path, format!("@ECHO off\r\necho {version}\r\n")).unwrap();
            path
        }

        /// R-2 遗留 3 / M3-1 第 0 节：PATH 上的旧版本**不能拦住**后面满足最低版本的安装。
        #[tokio::test]
        async fn too_old_on_path_does_not_block_a_newer_install() {
            let root = layout_root("old-path");
            let old_dir = root.join("PATH 上的 旧版本");
            versioned_cmd(&old_dir, "opencode", "1.17.3"); // 低于 1.19.0
                                                           // 后面那个位置上的可用版本：pnpm 的默认全局目录里就是直接放 .cmd 的布局。
            let new_dir = root.join("AppData\\Local\\pnpm");
            versioned_cmd(&new_dir, "opencode", "1.19.1");

            let vars = [
                ("PATH", old_dir.display().to_string()),
                (
                    "LOCALAPPDATA",
                    root.join("AppData\\Local").display().to_string(),
                ),
                (
                    "USERPROFILE",
                    root.join("Users\\张 三").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let data_dir = root.join("数据 目录");

            let install = discover_with_env(&OPENCODE, None, &data_dir, &env)
                .await
                .expect("发现不该报错")
                .expect("要找到可用的那个");
            assert!(!install.too_old, "1.19.1 满足最低版本");
            assert!(
                install.version.contains("1.19.1"),
                "用的应该是新版本：{}",
                install.version
            );
            // PATH 上那个旧版本要记下来（设置页据此提示）。
            let skipped = install.skipped_older.expect("要记下被跳过的旧版本");
            assert!(skipped.version.contains("1.17.3"), "{}", skipped.version);
            assert_eq!(skipped.source, DiscoverySource::Path);
        }

        /// R-6b：PATH 里写的是数据目录 tools 的 8.3 短路径，也要认出它在 tools 下（界面显示"已下载"）。
        #[tokio::test]
        async fn a_path_entry_inside_the_tools_dir_is_reported_as_downloaded_even_in_short_form() {
            let guard = layout_root("tools-short-a-rather-long-name");
            let data_dir = crate::pathnorm::normalize(&guard);
            let tools = tools_dir(&data_dir, &OPENCODE);
            versioned_cmd(&tools, "opencode", "1.19.1");
            let short_tools = short_form(&tools);

            let vars = [("PATH", short_tools.display().to_string())];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            // 候选里 tools 自己那份排在最前，所以让 tools 里没有 .cmd 以外的位置也行：
            // 直接用 `probe` 之前的分类函数验证。
            assert_eq!(
                classify_source(&tools, &data_dir, &OPENCODE, DiscoverySource::Path),
                DiscoverySource::ToolsDir
            );
            assert_eq!(
                classify_source(
                    &short_tools.join("opencode.cmd"),
                    &data_dir,
                    &OPENCODE,
                    DiscoverySource::Path
                ),
                DiscoverySource::ToolsDir
            );
            assert_eq!(
                classify_source(
                    &guard.join("elsewhere").join("opencode.cmd"),
                    &data_dir,
                    &OPENCODE,
                    DiscoverySource::Path
                ),
                DiscoverySource::Path
            );
            drop(env);
        }

        /// 所有候选都太旧时才标"版本过低"（返回第一个旧版本，没有 skipped_older）。
        #[tokio::test]
        async fn all_candidates_too_old_falls_back_to_the_old_one() {
            let root = layout_root("all-old");
            let old_dir = root.join("PATH 上的 旧版本");
            versioned_cmd(&old_dir, "opencode", "1.17.3");
            let also_old = root.join("AppData\\Local\\pnpm");
            versioned_cmd(&also_old, "opencode", "1.18.0");

            let vars = [
                ("PATH", old_dir.display().to_string()),
                (
                    "LOCALAPPDATA",
                    root.join("AppData\\Local").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&OPENCODE, None, &root.join("数据 目录"), &env)
                .await
                .expect("发现不该报错")
                .expect("都太旧时要把第一个返回去，给界面标「版本过低」");
            assert!(install.too_old);
            assert!(install.version.contains("1.17.3"));
            assert!(install.skipped_older.is_none(), "没有可用的就别提旧版本");
        }

        /// U77 第一部分：PATH 上先 2.x 后 1.x → 跳过 2.x 选用 1.x，并记下被跳过的 2.x。
        #[tokio::test]
        async fn opencode_v2_on_path_is_skipped_when_v1_follows() {
            let root = layout_root("u77-v2-then-v1");
            let v2_dir = root.join("v2-bin");
            let v1_dir = root.join("v1-bin");
            versioned_cmd(&v2_dir, "opencode", "2.6.0");
            versioned_cmd(&v1_dir, "opencode", "1.19.6");

            let path_val = format!("{};{}", v2_dir.display(), v1_dir.display());
            let vars = [
                ("PATH", path_val),
                (
                    "LOCALAPPDATA",
                    root.join("AppData\\Local").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&OPENCODE, None, &root.join("data"), &env)
                .await
                .expect("发现不该报错")
                .expect("应跳过 2.6.0 选中 1.19.6");
            assert!(
                install.version.contains("1.19.6"),
                "应选中 1.19.6，实际 {}",
                install.version
            );
            assert!(
                super::super::super::opencode::unsupported_version_reason(&install.version)
                    .is_none()
            );
            let skipped = install
                .skipped_unsupported
                .expect("应记下被跳过的 opencode 2.x");
            assert!(skipped.version.contains("2.6.0"), "{}", skipped.version);
            assert_eq!(skipped.source, DiscoverySource::Path);
        }

        /// U77 第一部分：PATH 上只有 2.x → 返回 2.x（不记 skipped_unsupported），由上层标暂不支持。
        #[tokio::test]
        async fn opencode_only_v2_falls_back_to_v2_for_unsupported_notice() {
            let root = layout_root("u77-only-v2");
            let v2_first = root.join("v2-first");
            let v2_second = root.join("v2-second");
            versioned_cmd(&v2_first, "opencode", "2.6.0");
            versioned_cmd(&v2_second, "opencode", "2.5.0");

            let path_val = format!("{};{}", v2_first.display(), v2_second.display());
            let vars = [
                ("PATH", path_val),
                (
                    "LOCALAPPDATA",
                    root.join("AppData\\Local").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&OPENCODE, None, &root.join("data"), &env)
                .await
                .expect("发现不该报错")
                .expect("只有 2.x 时应返回第一个 2.x 给界面标暂不支持");
            assert!(
                install.version.contains("2.6.0"),
                "应返回第一个 2.x，实际 {}",
                install.version
            );
            assert!(
                super::super::super::opencode::unsupported_version_reason(&install.version)
                    .is_some(),
                "返回的版本应命中暂不支持判定"
            );
            assert!(
                install.skipped_unsupported.is_none(),
                "没有找到可用 1.x 时不应记录 skipped_unsupported"
            );
        }

        /// U77 第一部分：PATH 上先 1.x 后 2.x → 直接选中 1.x，不记录 skipped_unsupported。
        #[tokio::test]
        async fn opencode_v1_before_v2_selects_v1_directly() {
            let root = layout_root("u77-v1-then-v2");
            let v1_dir = root.join("v1-bin");
            let v2_dir = root.join("v2-bin");
            versioned_cmd(&v1_dir, "opencode", "1.19.6");
            versioned_cmd(&v2_dir, "opencode", "2.6.0");

            let path_val = format!("{};{}", v1_dir.display(), v2_dir.display());
            let vars = [
                ("PATH", path_val),
                (
                    "LOCALAPPDATA",
                    root.join("AppData\\Local").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&OPENCODE, None, &root.join("data"), &env)
                .await
                .expect("发现不该报错")
                .expect("应选中排在前面的 1.19.6");
            assert!(install.version.contains("1.19.6"), "{}", install.version);
            assert!(install.skipped_unsupported.is_none());
        }

        /// U77 第一部分：手动指定 2.x 时不跳过、不回退到 PATH 上的 1.x；其他智能体（Claude 2.x）不受影响。
        #[tokio::test]
        async fn manual_opencode_v2_is_not_skipped_and_other_agents_keep_v2() {
            let root = layout_root("u77-manual-and-claude");
            let v2_dir = root.join("v2-manual");
            let v1_dir = root.join("v1-path");
            let v2_cmd = versioned_cmd(&v2_dir, "opencode", "2.6.0");
            versioned_cmd(&v1_dir, "opencode", "1.19.6");
            versioned_cmd(&v2_dir, "claude", "2.1.300");

            let vars = [
                ("PATH", format!("{};{}", v2_dir.display(), v1_dir.display())),
                (
                    "LOCALAPPDATA",
                    root.join("AppData\\Local").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let data_dir = root.join("data");

            // 手动指定 opencode 2.6.0：不跳过，直接返回 2.6.0。
            let manual = discover_with_env(
                &OPENCODE,
                Some(&v2_cmd.display().to_string()),
                &data_dir,
                &env,
            )
            .await
            .expect("探测手动路径不该报错")
            .expect("应返回手动指定的 2.6.0");
            assert!(manual.version.contains("2.6.0"), "{}", manual.version);
            assert!(!manual.auto);
            assert!(manual.skipped_unsupported.is_none());

            // Claude Code 2.1.300：不受 opencode 规则影响，照常自动发现。
            let claude = discover_with_env(&CLAUDE, None, &data_dir, &env)
                .await
                .expect("Claude 发现不该报错")
                .expect("应发现 Claude 2.1.300");
            assert!(claude.version.contains("2.1.300"), "{}", claude.version);
            assert!(claude.skipped_unsupported.is_none());
        }

        /// 候选都没有：返回 None（不是错误）。
        #[tokio::test]
        async fn nothing_found_is_none() {
            let root = layout_root("none");
            let vars = [
                ("PATH", root.join("空的 PATH").display().to_string()),
                (
                    "LOCALAPPDATA",
                    root.join("AppData\\Local").display().to_string(),
                ),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let found = discover_with_env(&CODEX, None, &root.join("数据 目录"), &env)
                .await
                .expect("发现不该报错");
            assert!(found.is_none());
        }

        /// 拆 `.cmd`：写一个假 shim 指到假 exe，确认解析到 exe。
        #[test]
        fn resolves_shim_to_exe_on_disk() {
            let guard = crate::test_util::TestDir::new("discovery-shim-a-rather-long-name");
            let tmp = short_form(&guard);
            let bin = tmp.join("node_modules").join("opencode-ai").join("bin");
            fs::create_dir_all(&bin).unwrap();
            let real_exe = bin.join("opencode.exe");
            fs::write(&real_exe, b"x").unwrap();
            let shim = tmp.join("opencode.cmd");
            fs::write(
                &shim,
                "@ECHO off\r\n\"%~dp0\\node_modules\\opencode-ai\\bin\\opencode.exe\" %*\r\n",
            )
            .unwrap();

            let resolved = resolve_launch_path(&shim);
            assert_same_path(&resolved, &real_exe);
        }

        /// codex 的 npm 布局（AI-3 第 5 节）：shim 转发 node + 包里的 .js，
        /// 要顺着包目录找到 `codex.exe`。
        #[test]
        fn resolves_codex_npm_shims_to_the_vendored_exe() {
            let guard = crate::test_util::TestDir::new("discovery-codex-shim-a-rather-long-name");
            let tmp = short_form(&guard);
            let real_exe = tmp
                .join("node_modules")
                .join("@openai")
                .join("codex")
                .join("node_modules")
                .join("@openai")
                .join("codex-win32-x64")
                .join("vendor")
                .join("x86_64-pc-windows-msvc")
                .join("bin")
                .join("codex.exe");
            fs::create_dir_all(real_exe.parent().unwrap()).unwrap();
            fs::write(&real_exe, b"x").unwrap();
            let bin = tmp
                .join("node_modules")
                .join("@openai")
                .join("codex")
                .join("bin");
            fs::create_dir_all(&bin).unwrap();
            fs::write(bin.join("codex.js"), b"// wrapper").unwrap();

            // .cmd 写法（%dp0%）。
            let cmd = tmp.join("codex.cmd");
            fs::write(
            &cmd,
            "@ECHO off\r\nGOTO start\r\n:start\r\n\"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        )
        .unwrap();
            assert_same_path(&resolve_launch_path(&cmd), &real_exe);

            // .ps1 写法（$basedir，正斜杠）。
            let ps1 = tmp.join("codex.ps1");
            fs::write(
            &ps1,
            "#!/usr/bin/env pwsh\n$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent\n& \"$basedir/node_modules/@openai/codex/bin/codex.js\" $args\n",
        )
        .unwrap();
            assert_same_path(&resolve_launch_path(&ps1), &real_exe);

            // 拆不出真实 exe 的 .ps1 不能当可执行文件用。
            let broken = tmp.join("broken.ps1");
            fs::write(&broken, "Write-Host 'hello'\n").unwrap();
            assert!(is_powershell_shim(&resolve_launch_path(&broken)));
        }

        #[test]
        fn extracts_node_script_refs_from_all_shim_styles() {
            let cmd = "\"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\"   %*";
            assert_eq!(
                extract_node_script_ref(cmd).as_deref(),
                Some("node_modules\\@openai\\codex\\bin\\codex.js")
            );
            let ps1 = "& \"$basedir/node_modules/@openai/codex/bin/codex.js\" $args";
            assert_eq!(
                extract_node_script_ref(ps1).as_deref(),
                Some("node_modules/@openai/codex/bin/codex.js")
            );
            assert!(extract_node_script_ref("no reference here").is_none());
        }
    }
}

/// Unix 版的发现测试：对应上面 Windows 那一套，用构造出来的目录树 + 假环境（`EnvView::fake`）
/// 验证候选顺序、可执行位、符号链接和 npm 包布局，目录名里照样带空格和中文。
// 外层只写 `cfg(test)`：clippy 靠它认出测试代码、放行 unwrap / expect；平台门控放在里面一层的子模块上。
#[cfg(test)]
mod unix_tests {
    #[cfg(unix)]
    mod unix {
        use super::super::*;
        use std::fs;
        use std::os::unix::fs::{symlink, PermissionsExt};

        fn layout_root(name: &str) -> crate::test_util::TestDir {
            crate::test_util::TestDir::new(&format!("zeeterm 发现测试 {name}"))
        }

        fn set_mode(path: &Path, mode: u32) {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }

        /// 写一个可执行的 shell 脚本（冒充智能体，`--version` 打印 `version`）。
        fn versioned(dir: &Path, command: &str, version: &str) -> PathBuf {
            fs::create_dir_all(dir).unwrap();
            let path = dir.join(command);
            fs::write(&path, format!("#!/bin/sh\necho {version}\n")).unwrap();
            set_mode(&path, 0o755);
            path
        }

        /// 写一个"原生二进制"：不以 `#!` 开头的可执行文件（内容是 ELF 魔数，不用真的能跑）。
        fn fake_native(path: &Path) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"\x7fELF fake native binary").unwrap();
            set_mode(path, 0o755);
        }

        fn env_pairs<'a>(vars: &'a [(&'a str, String)]) -> Vec<(&'a str, &'a str)> {
            vars.iter().map(|(k, v)| (*k, v.as_str())).collect()
        }

        fn candidates(spec: &AgentSpec, data_dir: &Path, env: &EnvView) -> Vec<PathBuf> {
            auto_candidates(spec, data_dir, env)
                .into_iter()
                .map(|candidate| candidate.path)
                .collect()
        }

        fn position(found: &[PathBuf], wanted: &Path) -> usize {
            found
                .iter()
                .position(|path| path == wanted)
                .unwrap_or_else(|| panic!("候选里没有 {}", wanted.display()))
        }

        #[test]
        fn hide_local_hook_is_inert_when_disabled() {
            let mut asked = false;
            assert!(!hide_local_with(false, |_| {
                asked = true;
                true
            }));
            assert!(!asked, "关闭时不应该去读环境变量");
            assert!(hide_local_with(true, |name| name == "ZEETERM_AGENT_HIDE_LOCAL"));
        }

        #[test]
        fn tools_dir_uses_plain_path_joins() {
            let dir = tools_dir(Path::new("/data/ZeeTerm"), &OPENCODE);
            assert_eq!(dir, PathBuf::from("/data/ZeeTerm/tools/opencode"));
            assert!(!needs_shell(Path::new("/usr/bin/opencode")));
            assert!(
                !needs_shell(Path::new("/tmp/odd/name.cmd")),
                ".cmd 在 Unix 上只是文件名"
            );
        }

        /// 候选顺序：数据目录 tools → PATH（按 PATH 里的顺序）→ 官方安装位置 → 各家全局目录。
        #[test]
        fn candidate_order_is_tools_then_path_then_known_locations() {
            let root = layout_root("order");
            let home = root.join("home/张 三");
            let data = root.join("数据 目录");
            let path_a = root.join("path a");
            let path_b = root.join("path b");
            let path_value = std::env::join_paths([&path_a, &path_b])
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let vars = [("HOME", home.display().to_string()), ("PATH", path_value)];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let found = candidates(&CLAUDE, &data, &env);

            let tools = data.join("tools/claude/claude");
            let official_local = home.join(".local/bin/claude");
            let official_old = home.join(".claude/local/claude");
            let npm_global = home.join(".npm-global/bin/claude");
            assert_eq!(found[0], tools, "一键下载的位置排第一");
            assert!(position(&found, &tools) < position(&found, &path_a.join("claude")));
            assert!(
                position(&found, &path_a.join("claude")) < position(&found, &path_b.join("claude"))
            );
            assert!(position(&found, &path_b.join("claude")) < position(&found, &official_local));
            assert!(position(&found, &official_local) < position(&found, &official_old));
            assert!(found.contains(&npm_global));
            // Windows 的扩展名候选一个都不该出现。
            assert!(
                found.iter().all(|path| path.extension().is_none()),
                "{found:?}"
            );
        }

        /// 各家官方安装位置和 npm / pnpm / yarn / bun / volta 的全局目录都在候选里。
        #[test]
        fn official_and_package_manager_dirs_are_candidates() {
            let root = layout_root("known");
            let home = root.join("home/用户 一");
            let codex_dir = root.join("另装 的 Codex");
            let queried = root.join("自定义 npm 前缀/bin");
            let queried_text = queried.display().to_string();
            let vars = [
                ("HOME", home.display().to_string()),
                ("CODEX_INSTALL_DIR", codex_dir.display().to_string()),
                ("PNPM_HOME", root.join("pnpm 主目录").display().to_string()),
                ("BUN_INSTALL", root.join("bun 安装").display().to_string()),
                ("VOLTA_HOME", root.join("volta 家").display().to_string()),
                (
                    "NPM_CONFIG_PREFIX",
                    root.join("npmrc 前缀").display().to_string(),
                ),
                ("XDG_DATA_HOME", root.join("xdg 数据").display().to_string()),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[queried_text.as_str()]);
            let data = root.join("data");

            let opencode = candidates(&OPENCODE, &data, &env);
            assert!(opencode.contains(&home.join(".opencode/bin/opencode")));

            let codex = candidates(&CODEX, &data, &env);
            assert!(
                codex.contains(&codex_dir.join("codex")),
                "$CODEX_INSTALL_DIR"
            );
            assert!(codex.contains(&home.join(".local/bin/codex")));
            assert!(
                position(&codex, &codex_dir.join("codex"))
                    < position(&codex, &home.join(".local/bin/codex")),
                "$CODEX_INSTALL_DIR 比 ~/.local/bin 优先"
            );

            for expected in [
                queried.join("codex"),
                root.join("npmrc 前缀/bin/codex"),
                home.join(".npm-global/bin/codex"),
                root.join("pnpm 主目录/codex"),
                root.join("xdg 数据/pnpm/codex"),
                home.join(".local/share/pnpm/codex"),
                home.join(".yarn/bin/codex"),
                root.join("bun 安装/bin/codex"),
                home.join(".bun/bin/codex"),
                root.join("volta 家/bin/codex"),
                home.join(".volta/bin/codex"),
            ] {
                assert!(
                    codex.contains(&expected),
                    "候选里没有 {}",
                    expected.display()
                );
            }
            // 问包管理器问到的目录排在猜出来的默认目录前面。
            assert!(
                position(&codex, &queried.join("codex"))
                    < position(&codex, &home.join(".npm-global/bin/codex"))
            );
        }

        #[test]
        fn without_a_home_directory_only_env_based_locations_remain() {
            let root = layout_root("no-home");
            let codex_dir = root.join("codex bin");
            let vars = [("CODEX_INSTALL_DIR", codex_dir.display().to_string())];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let found = candidates(&CODEX, &root.join("data"), &env);
            assert!(found.contains(&codex_dir.join("codex")));
            assert!(found.iter().all(|path| !path.ends_with(".local/bin/codex")));
        }

        /// 探测：可执行脚本读版本；没有执行位、目录、空文件、报错退出都被拒绝。
        #[tokio::test]
        async fn probe_reads_versions_and_refuses_non_executables() {
            let root = layout_root("probe");
            let dir = root.join("全局 bin");
            let ok = versioned(&dir, "opencode", "opencode 1.19.1");
            let install = probe(&OPENCODE, &ok, DiscoverySource::Path, true)
                .await
                .expect("要探到版本");
            assert_eq!(install.version, "opencode 1.19.1");
            assert!(!install.too_old && !install.needs_shell && install.auto);

            // 老版本只标记，不拦。
            fs::write(&ok, "#!/bin/sh\necho 1.17.3\n").unwrap();
            let install = probe(&OPENCODE, &ok, DiscoverySource::Path, true)
                .await
                .unwrap();
            assert!(install.too_old);

            // 没有执行位。
            set_mode(&ok, 0o644);
            let err = probe(&OPENCODE, &ok, DiscoverySource::Path, true)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("不是可执行文件"), "{err}");

            // 目录（哪怕有 x 位）不是可执行文件。
            let as_dir = dir.join("claude");
            fs::create_dir_all(&as_dir).unwrap();
            assert!(probe(&CLAUDE, &as_dir, DiscoverySource::Path, true)
                .await
                .is_err());

            // 报错退出。
            fs::write(&ok, "#!/bin/sh\nexit 3\n").unwrap();
            set_mode(&ok, 0o755);
            assert!(probe(&OPENCODE, &ok, DiscoverySource::Path, true)
                .await
                .is_err());
        }

        /// PATH 上不可执行的同名文件、同名目录都要跳过，继续找后面能用的。
        #[tokio::test]
        async fn non_executable_and_directory_entries_on_path_are_skipped() {
            let root = layout_root("skip");
            let bad_dir = root.join("坏的 bin");
            fs::create_dir_all(&bad_dir).unwrap();
            fs::write(bad_dir.join("opencode"), "#!/bin/sh\necho 9.9.9\n").unwrap(); // 0o644
            let dir_dir = root.join("目录 bin");
            fs::create_dir_all(dir_dir.join("opencode")).unwrap();
            let good_dir = root.join("好的 bin");
            versioned(&good_dir, "opencode", "opencode 1.19.2");

            let path_value = std::env::join_paths([&bad_dir, &dir_dir, &good_dir])
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let vars = [
                ("PATH", path_value),
                ("HOME", root.join("home").display().to_string()),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&OPENCODE, None, &root.join("data"), &env)
                .await
                .unwrap()
                .expect("要找到好的那个");
            assert_eq!(install.version, "opencode 1.19.2");
            assert_eq!(install.source, DiscoverySource::Path);
            assert!(
                install.path.ends_with("好的 bin/opencode"),
                "{}",
                install.path
            );
        }

        /// 符号链接：PATH 里放的是链接，探测和展示用链接指向的真实文件。
        #[tokio::test]
        async fn symlinks_are_resolved_to_the_real_executable() {
            let root = layout_root("symlink");
            let real = versioned(&root.join("真实 位置"), "claude", "2.1.300");
            let bin = root.join("link bin");
            fs::create_dir_all(&bin).unwrap();
            symlink(&real, bin.join("claude")).unwrap();

            let resolved = resolve_launch_path(&bin.join("claude"));
            assert_eq!(resolved, fs::canonicalize(&real).unwrap());

            let vars = [("PATH", bin.display().to_string())];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&CLAUDE, None, &root.join("data"), &env)
                .await
                .unwrap()
                .expect("要找到");
            assert_eq!(install.version, "2.1.300");
            assert_eq!(
                PathBuf::from(&install.path),
                fs::canonicalize(&real).unwrap()
            );

            // 指向不存在目标的断链：跳过，不报错。
            let broken = root.join("broken bin");
            fs::create_dir_all(&broken).unwrap();
            symlink(root.join("不存在"), broken.join("claude")).unwrap();
            let vars = [("PATH", broken.display().to_string())];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            assert!(discover_with_env(&CLAUDE, None, &root.join("data"), &env)
                .await
                .unwrap()
                .is_none());
        }

        /// npm 全局布局：`<前缀>/bin/codex` → 包里的 Node 脚本；旁边有平台包里的原生二进制，要直接启动它。
        #[test]
        fn npm_global_node_shim_resolves_to_the_vendored_native_binary() {
            let root = layout_root("npm-codex");
            let prefix = root.join("npm 前缀");
            let package = prefix.join("lib/node_modules/@openai/codex");
            fs::create_dir_all(package.join("bin")).unwrap();
            fs::write(package.join("package.json"), "{}").unwrap();
            let script = package.join("bin/codex.js");
            fs::write(&script, "#!/usr/bin/env node\nconsole.log('wrapper')\n").unwrap();
            set_mode(&script, 0o755);
            let native = package.join(
                "node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/codex/codex",
            );
            fake_native(&native);
            // 干扰项：同名但是脚本的、没执行位的，都不能被选中。
            let decoy_dir = package.join("node_modules/@openai/codex-linux-x64/vendor/aaa");
            fs::create_dir_all(&decoy_dir).unwrap();
            fs::write(decoy_dir.join("codex"), b"\x7fELF but not executable").unwrap();

            fs::create_dir_all(prefix.join("bin")).unwrap();
            symlink(
                "../lib/node_modules/@openai/codex/bin/codex.js",
                prefix.join("bin/codex"),
            )
            .unwrap();

            let resolved = resolve_launch_path(&prefix.join("bin/codex"));
            assert_eq!(resolved, fs::canonicalize(&native).unwrap());
            // 直接给脚本路径也一样（链接目标的文件名 codex.js 去掉扩展名就是 codex）。
            assert_eq!(
                resolve_launch_path(&script),
                fs::canonicalize(&native).unwrap()
            );
        }

        /// pnpm 的布局：平台包是并排的兄弟目录，不在主包里面。
        #[test]
        fn pnpm_style_sibling_platform_package_is_found() {
            let root = layout_root("pnpm-codex");
            let scope = root.join("store/.pnpm/@openai+codex@1.0.0/node_modules/@openai");
            let package = scope.join("codex");
            fs::create_dir_all(package.join("bin")).unwrap();
            fs::write(package.join("package.json"), "{}").unwrap();
            let script = package.join("bin/codex.js");
            fs::write(&script, "#!/usr/bin/env node\n").unwrap();
            set_mode(&script, 0o755);
            let native = scope.join("codex-linux-x64/vendor/x/codex/codex");
            fake_native(&native);

            let bin = root.join("pnpm home");
            fs::create_dir_all(&bin).unwrap();
            symlink(&script, bin.join("codex")).unwrap();
            assert_eq!(
                resolve_launch_path(&bin.join("codex")),
                fs::canonicalize(&native).unwrap()
            );
        }

        /// 找不到原生二进制时，退回 Node 脚本本身（`node` 在 PATH 里它仍然能跑）。
        #[test]
        fn a_node_script_without_a_native_binary_is_used_as_is() {
            let root = layout_root("node-only");
            let package = root.join("lib/node_modules/@anthropic-ai/claude-code");
            fs::create_dir_all(package.join("bin")).unwrap();
            fs::write(package.join("package.json"), "{}").unwrap();
            let script = package.join("cli.js");
            fs::write(&script, "#!/usr/bin/env node\n").unwrap();
            set_mode(&script, 0o755);
            let bin = root.join("bin");
            fs::create_dir_all(&bin).unwrap();
            symlink(&script, bin.join("claude")).unwrap();
            assert_eq!(
                resolve_launch_path(&bin.join("claude")),
                fs::canonicalize(&script).unwrap()
            );
        }

        /// npm 新版 Claude Code：bin 链接直接指向一个叫 `claude.exe` 的原生二进制（文件名里的 .exe 不影响）。
        #[test]
        fn a_link_straight_to_a_native_binary_is_kept() {
            let root = layout_root("claude-native");
            let native = root.join("lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe");
            fake_native(&native);
            let bin = root.join("bin");
            fs::create_dir_all(&bin).unwrap();
            symlink(&native, bin.join("claude")).unwrap();
            assert_eq!(
                resolve_launch_path(&bin.join("claude")),
                fs::canonicalize(&native).unwrap()
            );
        }

        #[test]
        fn node_scripts_are_recognised_by_their_shebang() {
            let root = layout_root("shebang");
            let write = |name: &str, body: &str| {
                let path = root.join(name);
                fs::write(&path, body).unwrap();
                path
            };
            assert!(is_node_script(&write("a", "#!/usr/bin/env node\nx")));
            assert!(is_node_script(&write("b", "#!/usr/bin/node\nx")));
            assert!(is_node_script(&write(
                "c",
                "#!/usr/bin/env -S node --flag\nx"
            )));
            assert!(is_node_script(&write("d", "#!/usr/local/bin/nodejs\nx")));
            assert!(
                !is_node_script(&write("e", "#!/bin/sh\nnode\n")),
                "只看第一行"
            );
            assert!(!is_node_script(&write("f", "#!/usr/bin/env python3\n")));
            assert!(!is_node_script(&write("g", "console.log('no shebang')")));
            assert!(!is_node_script(&root.join("不存在")));
        }

        /// 手动指定：只用它；没执行权限 / 不存在都报错、不回退到自动。
        #[tokio::test]
        async fn manual_path_must_be_executable_and_never_falls_back() {
            let root = layout_root("manual");
            let data = root.join("data");
            let path_dir = root.join("path bin");
            versioned(&path_dir, "opencode", "opencode 1.19.3");
            let vars = [("PATH", path_dir.display().to_string())];
            let env = EnvView::fake(&env_pairs(&vars), &[]);

            let manual = root.join("手动 目录");
            fs::create_dir_all(&manual).unwrap();
            let not_exec = manual.join("opencode");
            fs::write(&not_exec, "#!/bin/sh\necho 1.19.9\n").unwrap();
            let err = discover_with_env(
                &OPENCODE,
                Some(&not_exec.display().to_string()),
                &data,
                &env,
            )
            .await
            .expect_err("没有执行权限要报错，不能偷偷改用 PATH 里的");
            assert!(err.contains("手动指定"), "{err}");

            let missing = manual.join("没有这个");
            let err =
                discover_with_env(&OPENCODE, Some(&missing.display().to_string()), &data, &env)
                    .await
                    .unwrap_err();
            assert!(err.contains("不存在"), "{err}");

            set_mode(&not_exec, 0o755);
            let install = discover_with_env(
                &OPENCODE,
                Some(&not_exec.display().to_string()),
                &data,
                &env,
            )
            .await
            .unwrap()
            .expect("装好了");
            assert_eq!(install.source, DiscoverySource::Setting);
            assert!(!install.auto);
        }

        /// 旧版本不拦路：PATH 上的 1.17 排在前面，后面官方位置里有 1.19 就用后者并记下被跳过的。
        #[tokio::test]
        async fn too_old_on_path_does_not_block_a_newer_install() {
            let root = layout_root("old-path");
            let home = root.join("home");
            let old_dir = root.join("PATH 上的 旧版本");
            versioned(&old_dir, "opencode", "1.17.3");
            versioned(&home.join(".opencode/bin"), "opencode", "1.19.1");
            let vars = [
                ("PATH", old_dir.display().to_string()),
                ("HOME", home.display().to_string()),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&OPENCODE, None, &root.join("data"), &env)
                .await
                .unwrap()
                .expect("要找到可用的那个");
            assert!(!install.too_old);
            assert!(install.version.contains("1.19.1"));
            let skipped = install.skipped_older.expect("要记下被跳过的旧版本");
            assert!(skipped.version.contains("1.17.3"));
            assert_eq!(skipped.source, DiscoverySource::Path);
            assert_eq!(install.source, DiscoverySource::KnownLocation);
        }

        /// PATH 上先 2.x 后 1.x 时跳过 2.x 选 1.x；只有 2.x 才回退 2.x；手动指定 2.x 不跳过。
        #[tokio::test]
        async fn opencode_v2_on_path_is_skipped_when_v1_follows() {
            let root = layout_root("skip-v2");
            let v2_dir = root.join("v2 bin");
            let v1_dir = root.join("v1 bin");
            let v2_exe = versioned(&v2_dir, "opencode", "opencode 2.6.0");
            versioned(&v1_dir, "opencode", "opencode 1.19.6");

            let path_v2_then_v1 = std::env::join_paths([&v2_dir, &v1_dir])
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let vars = [
                ("PATH", path_v2_then_v1),
                ("HOME", root.join("home").display().to_string()),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&OPENCODE, None, &root.join("data"), &env)
                .await
                .unwrap()
                .expect("跳过 2.x 后应找到 1.x");
            assert_eq!(install.version, "opencode 1.19.6");
            let skipped = install.skipped_unsupported.expect("应记下跳过的 2.x");
            assert_eq!(skipped.version, "opencode 2.6.0");
            assert_eq!(skipped.source, DiscoverySource::Path);

            // 只有 2.x 时返回 2.x 且标记暂不支持。
            let vars_only_v2 = [
                ("PATH", v2_dir.display().to_string()),
                ("HOME", root.join("home").display().to_string()),
            ];
            let env_only_v2 = EnvView::fake(&env_pairs(&vars_only_v2), &[]);
            let only_v2 = discover_with_env(&OPENCODE, None, &root.join("data"), &env_only_v2)
                .await
                .unwrap()
                .expect("只有 2.x 时返回 2.x");
            assert_eq!(only_v2.version, "opencode 2.6.0");
            assert!(only_v2.skipped_unsupported.is_none());
            assert!(super::super::opencode::unsupported_version_reason(&only_v2.version).is_some());

            // 先 1.x 后 2.x 直接选 1.x，不记跳过。
            let path_v1_then_v2 = std::env::join_paths([&v1_dir, &v2_dir])
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let vars_v1_first = [
                ("PATH", path_v1_then_v2),
                ("HOME", root.join("home").display().to_string()),
            ];
            let env_v1_first = EnvView::fake(&env_pairs(&vars_v1_first), &[]);
            let v1_first = discover_with_env(&OPENCODE, None, &root.join("data"), &env_v1_first)
                .await
                .unwrap()
                .expect("先 1.x 应选 1.x");
            assert_eq!(v1_first.version, "opencode 1.19.6");
            assert!(v1_first.skipped_unsupported.is_none());

            // 手动指定 2.x 不跳过。
            let manual = discover_with_env(
                &OPENCODE,
                Some(&v2_exe.display().to_string()),
                &root.join("data"),
                &env,
            )
            .await
            .unwrap()
            .expect("手动指定 2.x 应直接返回");
            assert_eq!(manual.version, "opencode 2.6.0");
            assert_eq!(manual.source, DiscoverySource::Setting);
        }

        /// 数据目录 tools 里的优先于 PATH，并且来源标成"已下载"。
        #[tokio::test]
        async fn the_downloaded_copy_in_the_tools_dir_wins_over_path() {
            let root = layout_root("tools-first");
            let data = root.join("数据");
            versioned(&data.join("tools/opencode"), "opencode", "opencode 1.19.5");
            let path_dir = root.join("path bin");
            versioned(&path_dir, "opencode", "opencode 1.19.9");
            let vars = [("PATH", path_dir.display().to_string())];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let install = discover_with_env(&OPENCODE, None, &data, &env)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(install.version, "opencode 1.19.5");
            assert_eq!(install.source, DiscoverySource::ToolsDir);

            // PATH 里写的是 tools 目录时也认成"已下载"。
            assert_eq!(
                classify_source(
                    &data.join("tools/opencode/opencode"),
                    &data,
                    &OPENCODE,
                    DiscoverySource::Path
                ),
                DiscoverySource::ToolsDir
            );
            assert_eq!(
                classify_source(
                    &path_dir.join("opencode"),
                    &data,
                    &OPENCODE,
                    DiscoverySource::Path
                ),
                DiscoverySource::Path
            );
        }

        #[tokio::test]
        async fn nothing_found_is_none() {
            let root = layout_root("none");
            let vars = [
                ("PATH", root.join("空的 PATH").display().to_string()),
                ("HOME", root.join("home").display().to_string()),
            ];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            assert!(discover_with_env(&CODEX, None, &root.join("data"), &env)
                .await
                .unwrap()
                .is_none());
        }

        /// 子进程自成一个进程组：`build_command` 起的进程，组号等于它自己的进程号。
        #[tokio::test]
        async fn commands_are_started_in_their_own_process_group() {
            let mut cmd = build_command(Path::new("/bin/sleep"));
            cmd.arg("30")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut child = cmd.spawn().expect("起 sleep");
            let pid = child.id().expect("pid");
            // SAFETY: 只读取进程组号。
            let group = unsafe { libc::getpgid(pid as libc::pid_t) };
            assert_eq!(group, pid as libc::pid_t, "应该是自己进程组的组长");
            // SAFETY: 只读取本进程的进程组号。
            assert_ne!(group, unsafe { libc::getpgrp() }, "不能和 ZeeTerm 同组");
            crate::ai::agent::process::kill_process_tree(&mut child)
                .await
                .expect("结束");
        }

        /// PATH 里的空项和相对路径在 Unix 上指"当前目录"：GUI 应用的工作目录不可控，不能拿来找智能体。
        #[test]
        fn empty_and_relative_path_entries_are_ignored() {
            let root = layout_root("relative-path");
            let good = root.join("绝对 bin");
            let path_value = format!("::relative/bin:.:{}", good.display());
            let vars = [("PATH", path_value)];
            let env = EnvView::fake(&env_pairs(&vars), &[]);
            let found = candidates(&OPENCODE, &root.join("data"), &env);
            assert!(found.contains(&good.join("opencode")));
            assert!(found.iter().all(|path| path.is_absolute()), "{found:?}");
        }
    }
}

// macOS 的登录 shell PATH 合并：纯逻辑在 Linux 上一样能跑（真实的 `sh -l` 也是）。
#[cfg(all(test, unix))]
mod login_path_tests {
    use super::*;

    #[test]
    fn the_marked_path_is_extracted_even_with_profile_noise_around_it() {
        let noisy = format!("Welcome!\n{PATH_BEGIN}/opt/homebrew/bin:/usr/bin{PATH_END}\nbye");
        assert_eq!(
            extract_marked_path(&noisy).as_deref(),
            Some("/opt/homebrew/bin:/usr/bin")
        );
        assert_eq!(extract_marked_path("no markers"), None);
        assert_eq!(
            extract_marked_path(&format!("{PATH_BEGIN}  {PATH_END}")),
            None
        );
    }

    #[test]
    fn merging_keeps_order_drops_duplicates_and_relative_entries() {
        let merged = merge_path(
            Some("/opt/homebrew/bin:/usr/bin:relative"),
            std::ffi::OsStr::new("/usr/bin:/bin::"),
            &[PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/extra")],
        );
        assert_eq!(merged, "/opt/homebrew/bin:/usr/bin:/bin:/extra");
        // 登录 shell 没给：当前 PATH 原样在前。
        let merged = merge_path(None, std::ffi::OsStr::new("/usr/bin:/bin"), &[]);
        assert_eq!(merged, "/usr/bin:/bin");
    }

    #[test]
    fn a_real_login_shell_reports_its_path() {
        let path = query_login_shell_path(Path::new("/bin/sh"), Duration::from_secs(10))
            .expect("/bin/sh -l 应该能报出 PATH");
        assert!(path.contains('/'), "{path}");
    }

    #[test]
    fn a_shell_that_fails_or_hangs_gives_nothing_in_time() {
        assert_eq!(
            query_login_shell_path(Path::new("/nonexistent/shell"), Duration::from_secs(1)),
            None
        );
        // `false` 不认 `-l -c`，退出码非 0。
        assert_eq!(
            query_login_shell_path(Path::new("/bin/false"), Duration::from_secs(1)),
            None
        );
        // 卡住不退出的"shell"：到点杀掉，不会一直等。
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("临时目录");
        let hang = dir.path().join("hang.sh");
        std::fs::write(
            &hang,
            "#!/bin/sh
sleep 30
",
        )
        .expect("写脚本");
        std::fs::set_permissions(&hang, std::fs::Permissions::from_mode(0o755)).expect("权限");
        let started = std::time::Instant::now();
        assert_eq!(
            query_login_shell_path(&hang, Duration::from_millis(300)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(10), "超时没生效");
    }

    #[test]
    fn fallback_dirs_only_include_existing_ones_and_pick_the_nvm_default() {
        let home = tempfile::tempdir().expect("临时目录");
        let local_bin = home.path().join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).expect("建目录");
        let versions = home.path().join(".nvm").join("versions").join("node");
        for version in ["v18.19.0", "v20.11.0", "v20.9.0", "v22.1.0"] {
            std::fs::create_dir_all(versions.join(version).join("bin")).expect("建目录");
        }
        std::fs::create_dir_all(home.path().join(".nvm").join("alias")).expect("建目录");
        std::fs::write(
            home.path().join(".nvm").join("alias").join("default"),
            "20\n",
        )
        .expect("写别名");

        let dirs = fallback_path_dirs(Some(home.path()), None);
        assert!(dirs.contains(&local_bin));
        assert!(
            !dirs.contains(&home.path().join(".npm-global").join("bin")),
            "不存在的目录不加"
        );
        assert!(
            dirs.contains(&versions.join("v20.11.0").join("bin")),
            "{dirs:?}"
        );
        assert!(!dirs.contains(&versions.join("v22.1.0").join("bin")));

        // 别名不是版本号（lts/*）：取最高版本。
        std::fs::write(
            home.path().join(".nvm").join("alias").join("default"),
            "lts/*",
        )
        .expect("写别名");
        assert_eq!(
            nvm_default_bin(home.path()),
            Some(versions.join("v22.1.0").join("bin"))
        );
        // NVM_BIN 给了就用它。
        let nvm_bin = versions.join("v18.19.0").join("bin");
        let dirs = fallback_path_dirs(Some(home.path()), Some(nvm_bin.as_os_str()));
        assert!(dirs.contains(&nvm_bin));
    }
}
