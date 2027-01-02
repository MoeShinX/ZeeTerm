//! P1 直传可行性检测、方向与地址选择、双重身份确认与 10 分钟路由缓存。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::error::{reason_keys as rk, Reason, ZeetermError};
use crate::sftp::direct_copy::address::{
    candidate_endpoints, validate_username, CandidateEndpoint, ValidatedAddress,
};
use crate::sftp::direct_copy::ssh_config::{
    build_temp_ssh_config, parse_proxy_jump_chain, parse_ssh_g_output, JumpHopSpec,
    MAX_PROXY_JUMP_HOPS,
};
use crate::sftp::direct_copy::DirectHost;
use crate::sftp::server_copy::shell_quote;

/// P1 第 7 条：整个检测（两个方向、所有候选地址）共用的 30 秒总截止时间。
pub const DIRECT_PROBE_BUDGET: Duration = Duration::from_secs(30);

/// P1 第 7 条：检测成功的方向与地址在内存里缓存 10 分钟。
pub const DIRECT_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// 最低支持的 `rsync` 版本：3.1。
pub const MIN_RSYNC_VERSION: RsyncVersion = RsyncVersion {
    major: 3,
    minor: 1,
    patch: 0,
};

/// 解析出的 `rsync` 版本号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RsyncVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for RsyncVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// 从 `rsync --version` 的输出解析版本号（兼容 `rsync  version 3.5.0  protocol version 32` 等格式）。
pub fn parse_rsync_version(output: &str) -> Option<RsyncVersion> {
    let first_line = output.lines().next()?.trim();
    // 找到 "version" 词后面的第一个形如 major.minor[.patch] 的片段
    let tokens: Vec<&str> = first_line.split_whitespace().collect();
    for window in tokens.windows(2) {
        if window[0].eq_ignore_ascii_case("version") {
            if let Some(ver) = parse_version_token(window[1]) {
                return Some(ver);
            }
        }
    }
    tokens.iter().find_map(|tok| parse_version_token(tok))
}

fn parse_version_token(token: &str) -> Option<RsyncVersion> {
    let clean = token.trim_start_matches('v');
    let mut nums = clean.split('.');
    let major: u32 = parse_leading_digits(nums.next()?)?;
    let minor: u32 = parse_leading_digits(nums.next()?)?;
    let patch: u32 = nums.next().and_then(parse_leading_digits).unwrap_or(0);
    Some(RsyncVersion {
        major,
        minor,
        patch,
    })
}

fn parse_leading_digits(part: &str) -> Option<u32> {
    let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// 直传执行方向（以「源 A → 目标 B」为视角）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectDirection {
    /// 在源服务器 A 上运行 `rsync`，把数据推到目标服务器 B（优先尝试）。
    Push,
    /// 在目标服务器 B 上运行 `rsync`，从源服务器 A 拉取数据（A 推 B 不通时尝试）。
    Pull,
}

/// ZeeTerm 里保存的一端服务器连接规格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectEndpointSpec {
    /// 界面显示名（例如 `web-1`）。
    pub label: String,
    /// ZeeTerm 里保存的主机地址（域名、IPv4 或 IPv6）。
    pub saved_host: String,
    /// ZeeTerm 里保存的 SSH 端口。
    pub saved_port: u16,
    /// ZeeTerm 登录这台服务器时使用的用户名。
    pub username: String,
}

/// 单台服务器的本地前置检查结果（P1 第 1 条 + `$SSH_CONNECTION` + `boot_id`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPrerequisites {
    pub os: String,
    pub rsync_version: RsyncVersion,
    pub boot_id: String,
    pub has_ln_t: bool,
    pub ssh_connection: Option<String>,
}

/// 检测通过后确定的直传路由（方向 + 对端地址 + 登录用户）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectRoute {
    pub direction: DirectDirection,
    /// 被连接那一端（Push 时是目标 B，Pull 时是源 A）使用的地址。
    pub peer_address: ValidatedAddress,
    /// 被连接那一端使用的 SSH 端口。
    pub peer_port: u16,
    /// 被连接那一端使用的登录用户名。
    pub peer_username: String,
    /// 该地址是否取自对端 `$SSH_CONNECTION` 内网地址。
    pub from_ssh_connection: bool,
}

impl DirectRoute {
    /// 被连接端用于展示的 `host:port`。
    pub fn display_target(&self) -> String {
        self.peer_address.display_host_port(self.peer_port)
    }
}

/// 某一个方向上一次候选地址尝试（或因前置条件/超时未尝试）的记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectionAttempt {
    /// 尝试连接的目标描述（如 `10.0.0.2:22`；主机前置检查失败时尚未到具体地址则为 `None`）。
    pub target: Option<String>,
    /// 失败或「未检测」的结构化原因（含稳定 key 与中英文模板参数）。
    pub reason: Reason,
}

/// 两个方向都不可用时的完整诊断报告（弹窗需同时展示两个方向的具体原因）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectProbeReport {
    /// 「源推目标（A → B）」各候选地址的失败原因（或「未检测」）。
    pub push_attempts: Vec<DirectionAttempt>,
    /// 「目标拉源（B ← A）」各候选地址的失败原因（或「未检测」）。
    pub pull_attempts: Vec<DirectionAttempt>,
}

/// 直传检测的三种最终结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectProbeOutcome {
    /// 找到可用路由且通过双重身份确认。
    Available(DirectRoute),
    /// 两个方向均不可用（附带两个方向的具体原因）。
    Unavailable(DirectProbeReport),
    /// 用户取消了检测（临时文件已清理）。
    Cancelled,
}

struct Deadline {
    at: Instant,
}

impl Deadline {
    fn after(budget: Duration) -> Self {
        Self {
            at: Instant::now() + budget,
        }
    }

    fn remaining(&self) -> Option<Duration> {
        let rem = self.at.saturating_duration_since(Instant::now());
        (!rem.is_zero()).then_some(rem)
    }
}

fn not_checked_reason() -> Reason {
    Reason::new(rk::DIRECT_NOT_CHECKED, "未检测（已超过 30 秒总检测时限）")
}

fn probe_timeout_reason() -> Reason {
    Reason::new(rk::DIRECT_PROBE_TIMEOUT, "检测超过 30 秒截止时间，已停止")
}

fn exec_error_reason(host_label: &str, err: &ZeetermError) -> Reason {
    Reason::new(
        rk::DIRECT_EXEC_FAILED,
        format!("在 {host_label} 上执行检测命令失败：{err}"),
    )
    .with("host", host_label)
    .with("detail", err.to_string())
}

/// 生成随机 128 位十六进制标识（纯 `[0-9a-f]{32}`，不含任何特殊字符）。
fn random_hex_tag() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// 在单台主机上执行 P1 第 1 条前置条件探测（通过 `sh -s` 运行，不受 fish / csh 登录 shell 影响）。
async fn check_host_prerequisites(
    host: &dyn DirectHost,
    label: &str,
    deadline: &Deadline,
    cancel: &AtomicBool,
) -> Result<HostPrerequisites, StepFailure> {
    if cancel.load(Ordering::SeqCst) {
        return Err(StepFailure::Cancelled);
    }
    let Some(wait) = deadline.remaining() else {
        return Err(StepFailure::Reason(not_checked_reason()));
    };
    if host.is_closed() {
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_EXEC_FAILED,
                format!("在 {label} 上执行检测命令失败：连接已断开"),
            )
            .with("host", label)
            .with("detail", "connection closed"),
        ));
    }

    let script = concat!(
        "# zt-op: host-prereq\n",
        "LC_ALL=C\n",
        "export LC_ALL\n",
        "os=$(uname -s 2>/dev/null || printf unknown)\n",
        "printf 'OS=%s\\n' \"$os\"\n",
        "if [ \"$os\" != 'Linux' ]; then exit 0; fi\n",
        "if command -v ssh >/dev/null 2>&1; then printf 'HAS_SSH=1\\n'; else printf 'HAS_SSH=0\\n'; fi\n",
        "if command -v rsync >/dev/null 2>&1; then\n",
        "  printf 'HAS_RSYNC=1\\n'\n",
        "  rv=$(rsync --version 2>/dev/null | sed -n '1p')\n",
        "  printf 'RSYNC_LINE=%s\\n' \"$rv\"\n",
        "else\n",
        "  printf 'HAS_RSYNC=0\\n'\n",
        "fi\n",
        "if [ -r /proc/sys/kernel/random/boot_id ]; then\n",
        "  bid=$(tr -d ' \\t\\r\\n' </proc/sys/kernel/random/boot_id 2>/dev/null)\n",
        "  printf 'BOOT_ID=%s\\n' \"$bid\"\n",
        "else\n",
        "  printf 'BOOT_ID=\\n'\n",
        "fi\n",
        "has_ln_t=0\n",
        "lnt_dir=$(mktemp -d \"${TMPDIR:-/tmp}/.zeeterm-lnt-XXXXXX\" 2>/dev/null || printf '')\n",
        "if [ -z \"$lnt_dir\" ] && [ -n \"${HOME:-}\" ]; then\n",
        "  lnt_dir=\"$HOME/.zeeterm-lnt-$$\"\n",
        "  mkdir -m 700 -- \"$lnt_dir\" 2>/dev/null || lnt_dir=''\n",
        "fi\n",
        "if [ -n \"$lnt_dir\" ] && [ -d \"$lnt_dir\" ]; then\n",
        "  : > \"$lnt_dir/a\" 2>/dev/null || true\n",
        "  mkdir -- \"$lnt_dir/sub\" 2>/dev/null || true\n",
        "  if ln -T -- \"$lnt_dir/a\" \"$lnt_dir/b\" 2>/dev/null && ! ln -T -- \"$lnt_dir/a\" \"$lnt_dir/sub\" 2>/dev/null && [ ! -e \"$lnt_dir/sub/a\" ]; then\n",
        "    has_ln_t=1\n",
        "  fi\n",
        "  rm -rf -- \"$lnt_dir\" 2>/dev/null || true\n",
        "fi\n",
        "printf 'HAS_LN_T=%s\\n' \"$has_ln_t\"\n",
        "printf 'SSH_CONN=%s\\n' \"${SSH_CONNECTION:-}\"\n",
    );

    let capture = match host.exec_script(script, wait, cancel).await {
        Ok(c) => c,
        Err(_) if cancel.load(Ordering::SeqCst) => return Err(StepFailure::Cancelled),
        Err(err) => return Err(StepFailure::Reason(exec_error_reason(label, &err))),
    };
    if capture.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(StepFailure::Cancelled);
    }
    if capture.timed_out {
        return Err(StepFailure::Reason(probe_timeout_reason()));
    }
    if capture.exit_code != Some(0) {
        let detail = if capture.stderr.trim().is_empty() {
            format!("exit {:?}", capture.exit_code)
        } else {
            capture.stderr.trim().to_owned()
        };
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_EXEC_FAILED,
                format!("在 {label} 上执行检测命令失败：{detail}"),
            )
            .with("host", label)
            .with("detail", detail),
        ));
    }

    let mut os = String::new();
    let mut has_ssh = false;
    let mut has_rsync = false;
    let mut has_ln_t = false;
    let mut rsync_line = String::new();
    let mut boot_id = String::new();
    let mut ssh_conn = String::new();

    for line in capture.stdout.lines() {
        if let Some(v) = line.strip_prefix("OS=") {
            os = v.trim().to_owned();
        } else if let Some(v) = line.strip_prefix("HAS_SSH=") {
            has_ssh = v.trim() == "1";
        } else if let Some(v) = line.strip_prefix("HAS_RSYNC=") {
            has_rsync = v.trim() == "1";
        } else if let Some(v) = line.strip_prefix("HAS_LN_T=") {
            has_ln_t = v.trim() == "1";
        } else if let Some(v) = line.strip_prefix("RSYNC_LINE=") {
            rsync_line = v.trim().to_owned();
        } else if let Some(v) = line.strip_prefix("BOOT_ID=") {
            boot_id = v.trim().to_owned();
        } else if let Some(v) = line.strip_prefix("SSH_CONN=") {
            ssh_conn = v.trim().to_owned();
        }
    }

    if os != "Linux" {
        let shown_os = if os.is_empty() {
            "unknown".to_owned()
        } else {
            os
        };
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_NOT_LINUX,
                format!("{label} 不是 Linux 系统（当前是 {shown_os}），暂不支持直传"),
            )
            .with("host", label)
            .with("os", shown_os),
        ));
    }
    if !has_ssh {
        return Err(StepFailure::Reason(
            Reason::new(rk::DIRECT_NO_SSH, format!("{label} 上没有安装 ssh 客户端"))
                .with("host", label),
        ));
    }
    if !has_rsync {
        return Err(StepFailure::Reason(
            Reason::new(rk::DIRECT_NO_RSYNC, format!("{label} 上没有安装 rsync"))
                .with("host", label),
        ));
    }
    let Some(version) = parse_rsync_version(&rsync_line) else {
        let found = if rsync_line.is_empty() {
            "unknown".to_owned()
        } else {
            rsync_line
        };
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_RSYNC_TOO_OLD,
                format!(
                    "{label} 上的 rsync 版本过低或无法识别（当前 {found}，需要 3.1 或更高版本）"
                ),
            )
            .with("host", label)
            .with("version", found),
        ));
    };
    if version < MIN_RSYNC_VERSION {
        let ver_text = version.to_string();
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_RSYNC_TOO_OLD,
                format!("{label} 上的 rsync 版本过低（当前 {ver_text}，需要 3.1 或更高版本）"),
            )
            .with("host", label)
            .with("version", ver_text),
        ));
    }
    if boot_id.is_empty() {
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_NO_BOOT_ID,
                format!(
                    "读取不到 {label} 的开机标识（/proc/sys/kernel/random/boot_id），无法确认服务器身份"
                ),
            )
            .with("host", label),
        ));
    }
    if !has_ln_t {
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_NO_LN_T,
                format!("{label} 上的 ln 命令不支持 -T 选项，无法安全落盘同名文件，暂不支持直传"),
            )
            .with("host", label),
        ));
    }

    Ok(HostPrerequisites {
        os,
        rsync_version: version,
        boot_id,
        has_ln_t,
        ssh_connection: (!ssh_conn.is_empty()).then_some(ssh_conn),
    })
}

enum StepFailure {
    Reason(Reason),
    Cancelled,
}

/// 在对端登录目录创建 `0600` 随机校验文件并读回实时 `boot_id`（P1 第 5 条）。
async fn write_peer_identity_token(
    peer: &dyn DirectHost,
    peer_label: &str,
    token_name: &str,
    token_value: &str,
    deadline: &Deadline,
    cancel: &AtomicBool,
) -> Result<String, StepFailure> {
    if cancel.load(Ordering::SeqCst) {
        return Err(StepFailure::Cancelled);
    }
    let Some(wait) = deadline.remaining() else {
        return Err(StepFailure::Reason(not_checked_reason()));
    };
    let script = format!(
        concat!(
            "# zt-op: write-token\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "if [ -z \"${{HOME:-}}\" ]; then exit 2; fi\n",
            "p=\"$HOME/{token_name}\"\n",
            "rm -f -- \"$p\" 2>/dev/null || true\n",
            "(umask 077; set -C; printf '%s\\n' {quoted_val} > \"$p\") || exit 3\n",
            "chmod 600 -- \"$p\" || {{ rm -f -- \"$p\"; exit 4; }}\n",
            "if [ ! -r /proc/sys/kernel/random/boot_id ]; then rm -f -- \"$p\"; exit 5; fi\n",
            "bid=$(tr -d ' \\t\\r\\n' </proc/sys/kernel/random/boot_id 2>/dev/null)\n",
            "if [ -z \"$bid\" ]; then rm -f -- \"$p\"; exit 5; fi\n",
            "printf 'BOOT_ID=%s\\n' \"$bid\"\n",
        ),
        token_name = token_name,
        quoted_val = shell_quote(token_value),
    );
    let capture = match peer.exec_script(&script, wait, cancel).await {
        Ok(c) => c,
        Err(_) if cancel.load(Ordering::SeqCst) => {
            cleanup_home_temp_file(peer, token_name).await;
            return Err(StepFailure::Cancelled);
        }
        Err(err) => {
            cleanup_home_temp_file(peer, token_name).await;
            return Err(StepFailure::Reason(exec_error_reason(peer_label, &err)));
        }
    };
    if capture.cancelled || cancel.load(Ordering::SeqCst) {
        cleanup_home_temp_file(peer, token_name).await;
        return Err(StepFailure::Cancelled);
    }
    if capture.timed_out {
        cleanup_home_temp_file(peer, token_name).await;
        return Err(StepFailure::Reason(probe_timeout_reason()));
    }
    if capture.exit_code == Some(5) {
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_NO_BOOT_ID,
                format!(
                    "读取不到 {peer_label} 的开机标识（/proc/sys/kernel/random/boot_id），无法确认服务器身份"
                ),
            )
            .with("host", peer_label),
        ));
    }
    if capture.exit_code != Some(0) {
        cleanup_home_temp_file(peer, token_name).await;
        let detail = if capture.stderr.trim().is_empty() {
            format!("exit {:?}", capture.exit_code)
        } else {
            capture.stderr.trim().to_owned()
        };
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_EXEC_FAILED,
                format!("在 {peer_label} 上执行检测命令失败：{detail}"),
            )
            .with("host", peer_label)
            .with("detail", detail),
        ));
    }
    let boot_id = capture
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("BOOT_ID="))
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if boot_id.is_empty() {
        cleanup_home_temp_file(peer, token_name).await;
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_NO_BOOT_ID,
                format!(
                    "读取不到 {peer_label} 的开机标识（/proc/sys/kernel/random/boot_id），无法确认服务器身份"
                ),
            )
            .with("host", peer_label),
        ));
    }
    Ok(boot_id)
}

/// 尽力删除远端 `$HOME/<name>` 临时文件（失败或取消后清理用，使用独立非取消标志与短超时）。
async fn cleanup_home_temp_file(host: &dyn DirectHost, file_name: &str) {
    if host.is_closed() {
        return;
    }
    let never_cancel = AtomicBool::new(false);
    let script = format!(
        "# zt-op: remove-home-temp\nif [ -n \"${{HOME:-}}\" ]; then rm -f -- \"$HOME/{file_name}\" 2>/dev/null || true; fi\n"
    );
    let _ = host
        .exec_script(&script, Duration::from_secs(5), &never_cancel)
        .await;
}

/// 在执行机上写入 `0600` 临时 SSH 配置文件。
async fn write_runner_temp_ssh_config(
    runner: &dyn DirectHost,
    runner_label: &str,
    cfg_name: &str,
    deadline: &Deadline,
    cancel: &AtomicBool,
) -> Result<(), StepFailure> {
    if cancel.load(Ordering::SeqCst) {
        return Err(StepFailure::Cancelled);
    }
    let Some(wait) = deadline.remaining() else {
        return Err(StepFailure::Reason(not_checked_reason()));
    };
    let cfg_body = build_temp_ssh_config();
    let script = format!(
        concat!(
            "# zt-op: write-ssh-cfg\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "if [ -z \"${{HOME:-}}\" ]; then exit 2; fi\n",
            "cfg=\"$HOME/{cfg_name}\"\n",
            "rm -f -- \"$cfg\" 2>/dev/null || true\n",
            "(umask 077; set -C; printf '%s' {quoted_cfg} > \"$cfg\") || exit 3\n",
            "chmod 600 -- \"$cfg\" || {{ rm -f -- \"$cfg\"; exit 4; }}\n",
        ),
        cfg_name = cfg_name,
        quoted_cfg = shell_quote(cfg_body),
    );
    let capture = match runner.exec_script(&script, wait, cancel).await {
        Ok(c) => c,
        Err(_) if cancel.load(Ordering::SeqCst) => {
            cleanup_home_temp_file(runner, cfg_name).await;
            return Err(StepFailure::Cancelled);
        }
        Err(err) => {
            cleanup_home_temp_file(runner, cfg_name).await;
            return Err(StepFailure::Reason(exec_error_reason(runner_label, &err)));
        }
    };
    if capture.cancelled || cancel.load(Ordering::SeqCst) {
        cleanup_home_temp_file(runner, cfg_name).await;
        return Err(StepFailure::Cancelled);
    }
    if capture.timed_out {
        cleanup_home_temp_file(runner, cfg_name).await;
        return Err(StepFailure::Reason(probe_timeout_reason()));
    }
    if capture.exit_code != Some(0) {
        cleanup_home_temp_file(runner, cfg_name).await;
        let detail = if capture.stderr.trim().is_empty() {
            format!("exit {:?}", capture.exit_code)
        } else {
            capture.stderr.trim().to_owned()
        };
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_EXEC_FAILED,
                format!("在 {runner_label} 上执行检测命令失败：{detail}"),
            )
            .with("host", runner_label)
            .with("detail", detail),
        ));
    }
    Ok(())
}

/// 用 `ssh -F <cfg> -G` 递归检查目标与所有 `ProxyJump` 跳板机的生效配置，一旦出现 `ProxyCommand` 立即拒绝。
#[allow(clippy::too_many_arguments)]
async fn verify_no_proxy_command(
    runner: &dyn DirectHost,
    runner_label: &str,
    cfg_name: &str,
    user: &str,
    address: &ValidatedAddress,
    port: u16,
    deadline: &Deadline,
    cancel: &AtomicBool,
) -> Result<(), StepFailure> {
    let mut visited: HashSet<(Option<String>, String, Option<u16>)> = HashSet::new();
    let mut queue: Vec<(Option<String>, ValidatedAddress, Option<u16>, usize)> =
        vec![(Some(user.to_owned()), address.clone(), Some(port), 0usize)];

    while let Some((hop_user, hop_addr, hop_port, depth)) = queue.pop() {
        if cancel.load(Ordering::SeqCst) {
            return Err(StepFailure::Cancelled);
        }
        if depth > MAX_PROXY_JUMP_HOPS {
            return Err(StepFailure::Reason(
                Reason::new(
                    rk::DIRECT_SSH_CONFIG_ERROR,
                    format!(
                        "检查 {runner_label} 上的 SSH 配置（ssh -G）失败：ProxyJump 跳板层级超过 {MAX_PROXY_JUMP_HOPS} 跳"
                    ),
                )
                .with("runner", runner_label)
                .with("detail", "ProxyJump chain too deep"),
            ));
        }
        let visit_key = (
            hop_user.clone(),
            hop_addr.ssh_host().to_ascii_lowercase(),
            hop_port,
        );
        if !visited.insert(visit_key) {
            continue;
        }
        let Some(wait) = deadline.remaining() else {
            return Err(StepFailure::Reason(probe_timeout_reason()));
        };

        let mut flags = String::new();
        if let Some(p) = hop_port {
            flags.push_str(&format!(" -p {p}"));
        }
        if let Some(u) = &hop_user {
            flags.push_str(&format!(" -l {}", shell_quote(u)));
        }
        let target_display = match hop_port {
            Some(p) => hop_addr.display_host_port(p),
            None => hop_addr.ssh_host().to_owned(),
        };
        let script = format!(
            concat!(
                "# zt-op: ssh-g\n",
                "LC_ALL=C\n",
                "export LC_ALL\n",
                "ssh -F \"$HOME/{cfg_name}\"{flags} -G -- {quoted_host}\n",
            ),
            cfg_name = cfg_name,
            flags = flags,
            quoted_host = shell_quote(hop_addr.ssh_host()),
        );

        let capture = match runner.exec_script(&script, wait, cancel).await {
            Ok(c) => c,
            Err(_) if cancel.load(Ordering::SeqCst) => return Err(StepFailure::Cancelled),
            Err(err) => return Err(StepFailure::Reason(exec_error_reason(runner_label, &err))),
        };
        if capture.cancelled || cancel.load(Ordering::SeqCst) {
            return Err(StepFailure::Cancelled);
        }
        if capture.timed_out {
            return Err(StepFailure::Reason(probe_timeout_reason()));
        }
        if capture.exit_code != Some(0) {
            let detail = if capture.stderr.trim().is_empty() {
                format!("ssh -G exit {:?}", capture.exit_code)
            } else {
                first_meaningful_line(&capture.stderr)
            };
            return Err(StepFailure::Reason(
                Reason::new(
                    rk::DIRECT_SSH_CONFIG_ERROR,
                    format!("检查 {runner_label} 上的 SSH 配置（ssh -G）失败：{detail}"),
                )
                .with("runner", runner_label)
                .with("detail", detail),
            ));
        }

        let effective = parse_ssh_g_output(&capture.stdout);
        if effective.proxy_command.is_some() {
            return Err(StepFailure::Reason(
                Reason::new(
                    rk::DIRECT_PROXY_COMMAND,
                    format!(
                        "{runner_label} 的 SSH 配置对 {target_display} 使用了 ProxyCommand，无法保证每一跳的指纹校验安全参数，已拒绝直传（可改用 ProxyJump）"
                    ),
                )
                .with("runner", runner_label)
                .with("target", target_display),
            ));
        }
        if let Some(jump_chain) = effective.proxy_jump {
            let hops: Vec<JumpHopSpec> =
                parse_proxy_jump_chain(runner_label, &jump_chain).map_err(StepFailure::Reason)?;
            for jh in hops {
                queue.push((jh.user, jh.address, jh.port, depth + 1));
            }
        }
    }
    Ok(())
}

fn first_meaningful_line(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown error")
        .to_owned()
}

/// 将 `LC_ALL=C ssh -F <cfg> ...` 失败时的错误输出归类为具体的结构化 [`Reason`]（P1 第 6 条）。
pub fn classify_ssh_probe_error(
    runner_label: &str,
    address: &ValidatedAddress,
    port: u16,
    user: &str,
    stderr: &str,
) -> Reason {
    let target = address.display_host_port(port);
    let lower = stderr.to_ascii_lowercase();

    // 1. 主机指纹变化或已被标记为 @revoked（必须在未确认指纹之前判断：两者最后都会输出 Host key verification failed）
    if lower.contains("remote host identification has changed")
        || lower.contains("is marked as revoked")
        || lower.contains("offending ")
    {
        return Reason::new(
            rk::DIRECT_HOST_KEY_CHANGED,
            format!("{runner_label} 上记录的 {target} 主机指纹与对方当前指纹不一致（或已吊销），已拒绝连接"),
        )
        .with("runner", runner_label)
        .with("target", target);
    }

    // 2. 主机指纹未确认（StrictHostKeyChecking=yes + BatchMode=yes）
    if lower.contains("host key verification failed")
        || lower.contains("host key is known for")
        || lower.contains("are you sure you want to continue connecting")
    {
        let ssh_hint = address.manual_ssh_hint(user, port);
        return Reason::new(
            rk::DIRECT_HOST_KEY_UNCONFIRMED,
            format!(
                "{runner_label} 尚未确认 {target} 的主机指纹，请先在 {runner_label} 的终端里手动执行一次 `ssh {ssh_hint}` 确认指纹后再试"
            ),
        )
        .with("runner", runner_label)
        .with("target", target)
        .with("ssh_hint", ssh_hint);
    }

    // 3. 没有免密登录
    if lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("too many authentication failures")
    {
        return Reason::new(
            rk::DIRECT_AUTH_FAILED,
            format!("{runner_label} 无法免密登录 {target}（请先在两台服务器之间配置公钥免密登录）"),
        )
        .with("runner", runner_label)
        .with("target", target);
    }

    // 4. 域名解析失败
    if lower.contains("could not resolve hostname")
        || lower.contains("name or service not known")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("nodename nor servname provided")
    {
        return Reason::new(
            rk::DIRECT_DNS_FAILED,
            format!("{runner_label} 无法解析主机名 {target}"),
        )
        .with("runner", runner_label)
        .with("target", target);
    }

    // 5. 端口拒绝连接
    if lower.contains("connection refused") {
        return Reason::new(
            rk::DIRECT_CONNECTION_REFUSED,
            format!("{runner_label} 连接 {target} 被拒绝（端口未开放或防火墙拦截）"),
        )
        .with("runner", runner_label)
        .with("target", target);
    }

    // 6. 连接超时
    if lower.contains("timed out") || lower.contains("connect timeout") {
        return Reason::new(
            rk::DIRECT_CONNECT_TIMEOUT,
            format!("{runner_label} 连接 {target} 超时（网络不通或防火墙丢包）"),
        )
        .with("runner", runner_label)
        .with("target", target);
    }

    // 7. 其余网络 / 握手不通
    let detail = first_meaningful_line(stderr);
    Reason::new(
        rk::DIRECT_NETWORK_UNREACHABLE,
        format!("{runner_label} 无法连通 {target}：{detail}"),
    )
    .with("runner", runner_label)
    .with("target", target)
    .with("detail", detail)
}

/// 对一条确定的候选路由做完整安全检查与双重身份确认（P1 第 4、5 条）。
///
/// 无论成功、失败、超时还是取消，执行机上的临时 SSH 配置文件与对端家目录里的随机校验文件都会立刻删除。
/// 命中 10 分钟缓存时也必须调用本函数重做身份确认，绝不跳过。
pub async fn confirm_route_identity(
    source_host: &dyn DirectHost,
    source_spec: &DirectEndpointSpec,
    target_host: &dyn DirectHost,
    target_spec: &DirectEndpointSpec,
    route: &DirectRoute,
    budget: Duration,
    cancel: &AtomicBool,
) -> Result<(), DirectConfirmError> {
    let deadline = Deadline::after(budget);
    confirm_candidate_with_deadline(
        source_host,
        source_spec,
        target_host,
        target_spec,
        route,
        &deadline,
        cancel,
    )
    .await
    .map_err(|err| match err {
        StepFailure::Cancelled => DirectConfirmError::Cancelled,
        StepFailure::Reason(r) => DirectConfirmError::Failed(r),
    })
}

/// 路由身份确认失败的两种情况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectConfirmError {
    Failed(Reason),
    Cancelled,
}

async fn confirm_candidate_with_deadline(
    source_host: &dyn DirectHost,
    source_spec: &DirectEndpointSpec,
    target_host: &dyn DirectHost,
    target_spec: &DirectEndpointSpec,
    route: &DirectRoute,
    deadline: &Deadline,
    cancel: &AtomicBool,
) -> Result<(), StepFailure> {
    let (runner, runner_label, peer, peer_label) = match route.direction {
        DirectDirection::Push => (
            source_host,
            source_spec.label.as_str(),
            target_host,
            target_spec.label.as_str(),
        ),
        DirectDirection::Pull => (
            target_host,
            target_spec.label.as_str(),
            source_host,
            source_spec.label.as_str(),
        ),
    };

    // 再次按白名单确认用户名与端口（防止外部构造的 DirectRoute 绕过校验）。
    let user = validate_username(peer_label, &route.peer_username).map_err(StepFailure::Reason)?;
    if route.peer_port == 0 {
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_UNSAFE_ENDPOINT,
                format!("{peer_label} 的端口不能为 0"),
            )
            .with("host", peer_label)
            .with("detail", "port cannot be 0"),
        ));
    }

    let tag = random_hex_tag();
    let token_name = format!(".zeeterm-direct-id-{tag}");
    let token_value = random_hex_tag();
    let cfg_name = format!(".zeeterm-direct-ssh-{tag}");

    let expected_boot_id = write_peer_identity_token(
        peer,
        peer_label,
        &token_name,
        &token_value,
        deadline,
        cancel,
    )
    .await?;

    let result = async {
        write_runner_temp_ssh_config(runner, runner_label, &cfg_name, deadline, cancel).await?;
        verify_no_proxy_command(
            runner,
            runner_label,
            &cfg_name,
            &user,
            &route.peer_address,
            route.peer_port,
            deadline,
            cancel,
        )
        .await?;
        ssh_read_and_verify_peer_identity(
            runner,
            runner_label,
            &cfg_name,
            &user,
            &route.peer_address,
            route.peer_port,
            &token_name,
            &token_value,
            &expected_boot_id,
            deadline,
            cancel,
        )
        .await
    }
    .await;

    // 无论成功、失败、超时还是取消，两边的临时文件都立刻清掉。
    cleanup_home_temp_file(runner, &cfg_name).await;
    cleanup_home_temp_file(peer, &token_name).await;

    result
}

#[allow(clippy::too_many_arguments)]
async fn ssh_read_and_verify_peer_identity(
    runner: &dyn DirectHost,
    runner_label: &str,
    cfg_name: &str,
    user: &str,
    address: &ValidatedAddress,
    port: u16,
    token_name: &str,
    expected_token: &str,
    expected_boot_id: &str,
    deadline: &Deadline,
    cancel: &AtomicBool,
) -> Result<(), StepFailure> {
    if cancel.load(Ordering::SeqCst) {
        return Err(StepFailure::Cancelled);
    }
    let Some(wait) = deadline.remaining() else {
        return Err(StepFailure::Reason(probe_timeout_reason()));
    };

    // 远端命令固定发 'sh -s'，通过 stdin 喂给对方 POSIX sh，即使对方登录 shell 是 fish / csh 也完全一致。
    let script = format!(
        concat!(
            "# zt-op: ssh-probe\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "ssh -F \"$HOME/{cfg_name}\" -p {port} -l {quoted_user} -- {quoted_host} 'sh -s' <<'__ZT_REMOTE_EOF__'\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "tok=''\n",
            "if [ -n \"${{HOME:-}}\" ] && [ -r \"$HOME/{token_name}\" ]; then\n",
            "  tok=$(tr -d '\\r\\n' <\"$HOME/{token_name}\" 2>/dev/null)\n",
            "fi\n",
            "bid=''\n",
            "if [ -r /proc/sys/kernel/random/boot_id ]; then\n",
            "  bid=$(tr -d ' \\t\\r\\n' </proc/sys/kernel/random/boot_id 2>/dev/null)\n",
            "fi\n",
            "if command -v rsync >/dev/null 2>&1; then has_rsync=1; else has_rsync=0; fi\n",
            "printf 'REMOTE_TOKEN=%s\\nREMOTE_BOOT_ID=%s\\nREMOTE_RSYNC=%s\\n' \"$tok\" \"$bid\" \"$has_rsync\"\n",
            "__ZT_REMOTE_EOF__\n",
        ),
        cfg_name = cfg_name,
        port = port,
        quoted_user = shell_quote(user),
        quoted_host = shell_quote(address.ssh_host()),
        token_name = token_name,
    );

    let capture = match runner.exec_script(&script, wait, cancel).await {
        Ok(c) => c,
        Err(_) if cancel.load(Ordering::SeqCst) => return Err(StepFailure::Cancelled),
        Err(err) => return Err(StepFailure::Reason(exec_error_reason(runner_label, &err))),
    };
    if capture.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(StepFailure::Cancelled);
    }
    if capture.timed_out {
        // 如果剩余截止时间已耗尽，归为总截止超时；否则是连接本身无响应。
        if deadline.remaining().is_none() {
            return Err(StepFailure::Reason(probe_timeout_reason()));
        }
        let target = address.display_host_port(port);
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_CONNECT_TIMEOUT,
                format!("{runner_label} 连接 {target} 超时（网络不通或防火墙丢包）"),
            )
            .with("runner", runner_label)
            .with("target", target),
        ));
    }
    if capture.exit_code != Some(0) {
        return Err(StepFailure::Reason(classify_ssh_probe_error(
            runner_label,
            address,
            port,
            user,
            &capture.stderr,
        )));
    }

    let mut got_token = "";
    let mut got_boot_id = "";
    let mut got_rsync = false;
    for line in capture.stdout.lines() {
        if let Some(v) = line.strip_prefix("REMOTE_TOKEN=") {
            got_token = v.trim();
        } else if let Some(v) = line.strip_prefix("REMOTE_BOOT_ID=") {
            got_boot_id = v.trim();
        } else if let Some(v) = line.strip_prefix("REMOTE_RSYNC=") {
            got_rsync = v.trim() == "1";
        }
    }

    let target = address.display_host_port(port);
    if got_token != expected_token || got_boot_id != expected_boot_id {
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_IDENTITY_MISMATCH,
                format!(
                    "{runner_label} 连到的 {target} 与当前目标服务器不是同一台机器（随机校验文件或 boot_id 不一致）"
                ),
            )
            .with("runner", runner_label)
            .with("target", target),
        ));
    }
    if !got_rsync {
        return Err(StepFailure::Reason(
            Reason::new(
                rk::DIRECT_NO_RSYNC,
                format!("{target} 的非交互 SSH 环境里找不到 rsync"),
            )
            .with("host", target),
        ));
    }

    Ok(())
}

/// 按默认 30 秒总截止时间检测两台服务器之间能否直传（P1 入口）。
pub async fn probe_direct_route(
    source_host: &dyn DirectHost,
    source_spec: &DirectEndpointSpec,
    target_host: &dyn DirectHost,
    target_spec: &DirectEndpointSpec,
    cancel: &AtomicBool,
) -> DirectProbeOutcome {
    probe_direct_route_with_budget(
        source_host,
        source_spec,
        target_host,
        target_spec,
        DIRECT_PROBE_BUDGET,
        cancel,
    )
    .await
}

/// 指定总截止时间的直传检测（生产传 [`DIRECT_PROBE_BUDGET`] = 30 秒；单测可传更短时限）。
pub async fn probe_direct_route_with_budget(
    source_host: &dyn DirectHost,
    source_spec: &DirectEndpointSpec,
    target_host: &dyn DirectHost,
    target_spec: &DirectEndpointSpec,
    budget: Duration,
    cancel: &AtomicBool,
) -> DirectProbeOutcome {
    let deadline = Deadline::after(budget);

    // 1. 先检查源服务器 A 与目标服务器 B 的本地条件（Linux、ssh、rsync >= 3.1、boot_id）。
    let prereq_a =
        match check_host_prerequisites(source_host, &source_spec.label, &deadline, cancel).await {
            Ok(p) => Ok(p),
            Err(StepFailure::Cancelled) => return DirectProbeOutcome::Cancelled,
            Err(StepFailure::Reason(r)) => Err(r),
        };
    let prereq_b = match &prereq_a {
        Ok(_) => match check_host_prerequisites(target_host, &target_spec.label, &deadline, cancel)
            .await
        {
            Ok(p) => Ok(p),
            Err(StepFailure::Cancelled) => return DirectProbeOutcome::Cancelled,
            Err(StepFailure::Reason(r)) => Err(r),
        },
        Err(_) if deadline.remaining().is_none() => Err(not_checked_reason()),
        Err(_) => {
            match check_host_prerequisites(target_host, &target_spec.label, &deadline, cancel).await
            {
                Ok(p) => Ok(p),
                Err(StepFailure::Cancelled) => return DirectProbeOutcome::Cancelled,
                Err(StepFailure::Reason(r)) => Err(r),
            }
        }
    };

    // 任一端连基本条件（Linux / ssh / rsync >= 3.1 / boot_id）都不满足：两个方向都不可用，直接给出原因。
    let (prereq_a, prereq_b) = match (prereq_a, prereq_b) {
        (Err(ra), Err(rb)) => {
            return DirectProbeOutcome::Unavailable(DirectProbeReport {
                push_attempts: vec![
                    DirectionAttempt {
                        target: None,
                        reason: ra.clone(),
                    },
                    DirectionAttempt {
                        target: None,
                        reason: rb.clone(),
                    },
                ],
                pull_attempts: vec![
                    DirectionAttempt {
                        target: None,
                        reason: rb.clone(),
                    },
                    DirectionAttempt {
                        target: None,
                        reason: ra.clone(),
                    },
                ],
            });
        }
        (Err(ra), Ok(_)) => {
            return DirectProbeOutcome::Unavailable(DirectProbeReport {
                push_attempts: vec![DirectionAttempt {
                    target: None,
                    reason: ra.clone(),
                }],
                pull_attempts: vec![DirectionAttempt {
                    target: None,
                    reason: ra.clone(),
                }],
            });
        }
        (Ok(_), Err(rb)) => {
            return DirectProbeOutcome::Unavailable(DirectProbeReport {
                push_attempts: vec![DirectionAttempt {
                    target: None,
                    reason: rb.clone(),
                }],
                pull_attempts: vec![DirectionAttempt {
                    target: None,
                    reason: rb.clone(),
                }],
            });
        }
        (Ok(pa), Ok(pb)) => (pa, pb),
    };

    // 2. 先试方向一：A 推 B（执行机 A → 连接目标 B）。
    let push_attempts = match try_direction(
        DirectDirection::Push,
        source_host,
        source_spec,
        target_host,
        target_spec,
        prereq_b.ssh_connection.as_deref(),
        &deadline,
        cancel,
    )
    .await
    {
        DirectionResult::Success(route) => return DirectProbeOutcome::Available(route),
        DirectionResult::Cancelled => return DirectProbeOutcome::Cancelled,
        DirectionResult::Failed(attempts) => attempts,
    };

    // 3. 再试方向二：B 拉 A（执行机 B → 连接源 A）。
    let pull_attempts = match try_direction(
        DirectDirection::Pull,
        source_host,
        source_spec,
        target_host,
        target_spec,
        prereq_a.ssh_connection.as_deref(),
        &deadline,
        cancel,
    )
    .await
    {
        DirectionResult::Success(route) => return DirectProbeOutcome::Available(route),
        DirectionResult::Cancelled => return DirectProbeOutcome::Cancelled,
        DirectionResult::Failed(attempts) => attempts,
    };

    DirectProbeOutcome::Unavailable(DirectProbeReport {
        push_attempts,
        pull_attempts,
    })
}

enum DirectionResult {
    Success(DirectRoute),
    Failed(Vec<DirectionAttempt>),
    Cancelled,
}

#[allow(clippy::too_many_arguments)]
async fn try_direction(
    direction: DirectDirection,
    source_host: &dyn DirectHost,
    source_spec: &DirectEndpointSpec,
    target_host: &dyn DirectHost,
    target_spec: &DirectEndpointSpec,
    peer_ssh_connection: Option<&str>,
    deadline: &Deadline,
    cancel: &AtomicBool,
) -> DirectionResult {
    let peer_spec = match direction {
        DirectDirection::Push => target_spec,
        DirectDirection::Pull => source_spec,
    };

    if cancel.load(Ordering::SeqCst) {
        return DirectionResult::Cancelled;
    }

    let peer_user = match validate_username(&peer_spec.label, &peer_spec.username) {
        Ok(u) => u,
        Err(reason) => {
            return DirectionResult::Failed(vec![DirectionAttempt {
                target: None,
                reason,
            }]);
        }
    };

    let candidates: Vec<CandidateEndpoint> = match candidate_endpoints(
        &peer_spec.label,
        &peer_spec.saved_host,
        peer_spec.saved_port,
        peer_ssh_connection,
    ) {
        Ok(list) => list,
        Err(reason) => {
            return DirectionResult::Failed(vec![DirectionAttempt {
                target: None,
                reason,
            }]);
        }
    };

    let mut attempts = Vec::with_capacity(candidates.len());
    for (idx, candidate) in candidates.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return DirectionResult::Cancelled;
        }
        if deadline.remaining().is_none() {
            for rest in &candidates[idx..] {
                attempts.push(DirectionAttempt {
                    target: Some(rest.display_target()),
                    reason: not_checked_reason(),
                });
            }
            return DirectionResult::Failed(attempts);
        }

        let route = DirectRoute {
            direction,
            peer_address: candidate.address.clone(),
            peer_port: candidate.port,
            peer_username: peer_user.clone(),
            from_ssh_connection: candidate.from_ssh_connection,
        };

        match confirm_candidate_with_deadline(
            source_host,
            source_spec,
            target_host,
            target_spec,
            &route,
            deadline,
            cancel,
        )
        .await
        {
            Ok(()) => return DirectionResult::Success(route),
            Err(StepFailure::Cancelled) => return DirectionResult::Cancelled,
            Err(StepFailure::Reason(reason)) => {
                let hit_budget_end = reason.key() == rk::DIRECT_PROBE_TIMEOUT
                    || reason.key() == rk::DIRECT_NOT_CHECKED;
                attempts.push(DirectionAttempt {
                    target: Some(candidate.display_target()),
                    reason,
                });
                if hit_budget_end {
                    for rest in &candidates[idx + 1..] {
                        attempts.push(DirectionAttempt {
                            target: Some(rest.display_target()),
                            reason: not_checked_reason(),
                        });
                    }
                    return DirectionResult::Failed(attempts);
                }
            }
        }
    }

    DirectionResult::Failed(attempts)
}

/// P1 第 7 条：直传方向与地址的 10 分钟内存缓存。
///
/// - 键包含两端的 `server_key` 和 `connection_epoch`，任何一边断线重连换了新连接都会自然失效；
/// - 也可调用 [`DirectRouteCache::invalidate_host`] 主动按主机清除；
/// - 缓存**只跳过方向和候选地址的试探**：[`resolve_direct_route`] 命中缓存时每次都会重新执行第 5 条的双重身份确认。
#[derive(Default)]
pub struct DirectRouteCache {
    entries: Mutex<HashMap<RouteCacheKey, CachedRoute>>,
    ttl: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RouteCacheKey {
    source_key: String,
    source_epoch: u64,
    target_key: String,
    target_epoch: u64,
}

#[derive(Debug, Clone)]
struct CachedRoute {
    route: DirectRoute,
    cached_at: Instant,
}

impl DirectRouteCache {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            ttl: Some(DIRECT_CACHE_TTL),
        }
    }

    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            ttl: Some(ttl),
        }
    }

    fn ttl(&self) -> Duration {
        self.ttl.unwrap_or(DIRECT_CACHE_TTL)
    }

    /// 读取未过期的缓存路由（注意：业务层应使用 [`resolve_direct_route`] 以确保重做身份确认）。
    pub fn get(
        &self,
        source_host: &dyn DirectHost,
        target_host: &dyn DirectHost,
        now: Instant,
    ) -> Option<DirectRoute> {
        if source_host.is_closed() || target_host.is_closed() {
            return None;
        }
        let key = RouteCacheKey {
            source_key: source_host.server_key().to_owned(),
            source_epoch: source_host.connection_epoch(),
            target_key: target_host.server_key().to_owned(),
            target_epoch: target_host.connection_epoch(),
        };
        let ttl = self.ttl();
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, entry| now.saturating_duration_since(entry.cached_at) < ttl);
        guard.get(&key).map(|entry| entry.route.clone())
    }

    pub fn put(
        &self,
        source_host: &dyn DirectHost,
        target_host: &dyn DirectHost,
        route: DirectRoute,
        now: Instant,
    ) {
        let key = RouteCacheKey {
            source_key: source_host.server_key().to_owned(),
            source_epoch: source_host.connection_epoch(),
            target_key: target_host.server_key().to_owned(),
            target_epoch: target_host.connection_epoch(),
        };
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                key,
                CachedRoute {
                    route,
                    cached_at: now,
                },
            );
    }

    /// 任一端断开或重连时主动清掉与该服务器相关的所有缓存项。
    pub fn invalidate_host(&self, server_key: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|k, _| k.source_key != server_key && k.target_key != server_key);
    }
}

/// 结合 10 分钟内存缓存解析直传路由（P1 第 7 条）：
/// - 命中未过期缓存时：跳过方向与多地址试探，但**必定重做一次随机文件 + `boot_id` 身份确认**；
///   若确认通过直接返回，若确认失败则作废缓存并重新按完整预算检测；
/// - 未命中缓存时：跑完整检测，成功后写入缓存。
pub async fn resolve_direct_route(
    cache: &DirectRouteCache,
    source_host: &dyn DirectHost,
    source_spec: &DirectEndpointSpec,
    target_host: &dyn DirectHost,
    target_spec: &DirectEndpointSpec,
    budget: Duration,
    cancel: &AtomicBool,
) -> DirectProbeOutcome {
    let deadline = Deadline::after(budget);
    let now = Instant::now();

    if let Some(cached_route) = cache.get(source_host, target_host, now) {
        match confirm_candidate_with_deadline(
            source_host,
            source_spec,
            target_host,
            target_spec,
            &cached_route,
            &deadline,
            cancel,
        )
        .await
        {
            Ok(()) => return DirectProbeOutcome::Available(cached_route),
            Err(StepFailure::Cancelled) => return DirectProbeOutcome::Cancelled,
            Err(StepFailure::Reason(_)) => {
                cache.invalidate_host(source_host.server_key());
                cache.invalidate_host(target_host.server_key());
            }
        }
    }

    let Some(remaining) = deadline.remaining() else {
        return DirectProbeOutcome::Unavailable(DirectProbeReport {
            push_attempts: vec![DirectionAttempt {
                target: None,
                reason: probe_timeout_reason(),
            }],
            pull_attempts: vec![DirectionAttempt {
                target: None,
                reason: not_checked_reason(),
            }],
        });
    };

    let outcome = probe_direct_route_with_budget(
        source_host,
        source_spec,
        target_host,
        target_spec,
        remaining,
        cancel,
    )
    .await;
    if let DirectProbeOutcome::Available(ref route) = outcome {
        cache.put(source_host, target_host, route.clone(), Instant::now());
    }
    outcome
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::error::reason_keys as rk;
    use crate::sftp::direct_copy::validate_address;
    use crate::ssh::connection::ExecCapture;
    use crate::ssh::BoxFuture;

    /// 内存里的共享家目录存储（可让两台假机器共享同一个 `Arc<Mutex<HashMap<String, String>>>` 模拟 NFS 家目录）。
    type HomeStore = Arc<Mutex<HashMap<String, String>>>;

    /// 从执行机发起一次 `ssh` 到某目标时的模拟行为。
    #[derive(Clone)]
    enum SshOutcome {
        /// 连通到指定假机器（读取它的家目录与 `boot_id`）。
        ConnectTo {
            home: HomeStore,
            boot_id: String,
            has_rsync: bool,
        },
        /// `ssh` 进程以非 0 退出并输出指定 stderr。
        FailStderr(String),
        /// 延迟指定时间后超时或返回错误（用于测 30 秒总截止时间与取消）。
        DelayThenStderr(Duration, String),
    }

    /// 内存假服务器：完整校验写入的临时文件权限脚本、记录临时文件清理与执行次数。
    struct FakeHost {
        key: String,
        epoch: AtomicU64,
        closed: AtomicBool,
        os: String,
        has_ssh: bool,
        has_rsync: bool,
        has_ln_t: bool,
        rsync_version_line: String,
        boot_id: Option<String>,
        ssh_connection: Option<String>,
        home: HomeStore,
        /// `ssh -G` 按目标 `host` 返回的模拟输出。
        ssh_g_by_host: Mutex<HashMap<String, Result<String, String>>>,
        /// `ssh` 实际拨号按 `(user, host, port)` 返回的模拟结果。
        ssh_routes: Mutex<HashMap<(String, String, u16), SshOutcome>>,
        pub prereq_calls: AtomicUsize,
        pub ssh_probe_calls: AtomicUsize,
        pub write_token_calls: AtomicUsize,
        pub last_written_ssh_cfg: Mutex<Option<String>>,
    }

    impl FakeHost {
        fn linux(key: &str, boot_id: &str, ssh_conn: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                key: key.to_owned(),
                epoch: AtomicU64::new(1),
                closed: AtomicBool::new(false),
                os: "Linux".to_owned(),
                has_ssh: true,
                has_rsync: true,
                has_ln_t: true,
                rsync_version_line: "rsync  version 3.5.0  protocol version 32".to_owned(),
                boot_id: Some(boot_id.to_owned()),
                ssh_connection: ssh_conn.map(str::to_owned),
                home: Arc::new(Mutex::new(HashMap::new())),
                ssh_g_by_host: Mutex::new(HashMap::new()),
                ssh_routes: Mutex::new(HashMap::new()),
                prereq_calls: AtomicUsize::new(0),
                ssh_probe_calls: AtomicUsize::new(0),
                write_token_calls: AtomicUsize::new(0),
                last_written_ssh_cfg: Mutex::new(None),
            })
        }

        fn allow_ssh_to(&self, user: &str, host: &str, port: u16, peer: &FakeHost) {
            self.ssh_routes.lock().unwrap().insert(
                (user.to_owned(), host.to_owned(), port),
                SshOutcome::ConnectTo {
                    home: Arc::clone(&peer.home),
                    boot_id: peer.boot_id.clone().unwrap_or_default(),
                    has_rsync: peer.has_rsync,
                },
            );
        }

        fn fail_ssh_to(&self, user: &str, host: &str, port: u16, stderr: &str) {
            self.ssh_routes.lock().unwrap().insert(
                (user.to_owned(), host.to_owned(), port),
                SshOutcome::FailStderr(stderr.to_owned()),
            );
        }

        fn slow_ssh_to(&self, user: &str, host: &str, port: u16, delay: Duration, stderr: &str) {
            self.ssh_routes.lock().unwrap().insert(
                (user.to_owned(), host.to_owned(), port),
                SshOutcome::DelayThenStderr(delay, stderr.to_owned()),
            );
        }

        fn set_ssh_g(&self, host: &str, stdout: &str) {
            self.ssh_g_by_host
                .lock()
                .unwrap()
                .insert(host.to_owned(), Ok(stdout.to_owned()));
        }

        fn remaining_temp_files(&self) -> Vec<String> {
            self.home.lock().unwrap().keys().cloned().collect()
        }

        fn simulate_reconnect(&self) {
            self.epoch.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn ok_capture(stdout: String) -> ExecCapture {
        ExecCapture {
            stdout,
            stderr: String::new(),
            stdout_truncated_bytes: 0,
            stderr_truncated_bytes: 0,
            exit_code: Some(0),
            timed_out: false,
            cancelled: false,
            duration_ms: 1,
        }
    }

    fn err_capture(code: u32, stderr: String) -> ExecCapture {
        ExecCapture {
            stdout: String::new(),
            stderr,
            stdout_truncated_bytes: 0,
            stderr_truncated_bytes: 0,
            exit_code: Some(code),
            timed_out: false,
            cancelled: false,
            duration_ms: 1,
        }
    }

    fn extract_single_quoted_after(script: &str, needle: &str) -> Option<String> {
        let idx = script.find(needle)?;
        let rest = &script[idx + needle.len()..];
        let start = rest.find('\'')?;
        let mut chars = rest[start + 1..].chars().peekable();
        let mut out = String::new();
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                // 处理 '\'' 转义
                let tail: String = chars.clone().take(3).collect();
                if tail == "\\''" {
                    let _ = chars.next();
                    let _ = chars.next();
                    let _ = chars.next();
                    out.push('\'');
                    continue;
                }
                return Some(out);
            }
            out.push(ch);
        }
        None
    }

    fn extract_home_filename(script: &str, prefix: &str) -> Option<String> {
        let pos = script.find(prefix)?;
        let name: String = script[pos..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        (!name.is_empty()).then_some(name)
    }

    impl DirectHost for FakeHost {
        fn server_key(&self) -> &str {
            &self.key
        }

        fn connection_epoch(&self) -> u64 {
            self.epoch.load(Ordering::SeqCst)
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }

        fn exec_script<'a>(
            &'a self,
            script: &'a str,
            wait: Duration,
            cancel: &'a AtomicBool,
        ) -> BoxFuture<'a, Result<ExecCapture, ZeetermError>> {
            Box::pin(async move {
                if cancel.load(Ordering::SeqCst) {
                    return Ok(ExecCapture {
                        stdout: String::new(),
                        stderr: String::new(),
                        stdout_truncated_bytes: 0,
                        stderr_truncated_bytes: 0,
                        exit_code: None,
                        timed_out: false,
                        cancelled: true,
                        duration_ms: 0,
                    });
                }

                if script.starts_with("# zt-op: host-prereq\n") {
                    self.prereq_calls.fetch_add(1, Ordering::SeqCst);
                    let mut out = format!("OS={}\n", self.os);
                    if self.os == "Linux" {
                        out.push_str(&format!(
                            "HAS_SSH={}\nHAS_RSYNC={}\n",
                            usize::from(self.has_ssh),
                            usize::from(self.has_rsync)
                        ));
                        if self.has_rsync {
                            out.push_str(&format!("RSYNC_LINE={}\n", self.rsync_version_line));
                        }
                        out.push_str(&format!(
                            "BOOT_ID={}\nHAS_LN_T={}\nSSH_CONN={}\n",
                            self.boot_id.as_deref().unwrap_or(""),
                            usize::from(self.has_ln_t),
                            self.ssh_connection.as_deref().unwrap_or("")
                        ));
                    }
                    return Ok(ok_capture(out));
                }

                if script.starts_with("# zt-op: write-token\n") {
                    self.write_token_calls.fetch_add(1, Ordering::SeqCst);
                    assert!(
                        script.contains("umask 077") && script.contains("chmod 600"),
                        "token 临时文件必须以 0600 权限创建"
                    );
                    let name = extract_home_filename(script, ".zeeterm-direct-id-")
                        .expect("token filename");
                    let val = extract_single_quoted_after(script, "printf '%s\\n' ")
                        .expect("quoted token value");
                    let Some(bid) = &self.boot_id else {
                        return Ok(err_capture(5, String::new()));
                    };
                    self.home.lock().unwrap().insert(name, val);
                    return Ok(ok_capture(format!("BOOT_ID={bid}\n")));
                }

                if script.starts_with("# zt-op: write-ssh-cfg\n") {
                    assert!(
                        script.contains("umask 077") && script.contains("chmod 600"),
                        "临时 ssh 配置必须以 0600 权限创建"
                    );
                    let name = extract_home_filename(script, ".zeeterm-direct-ssh-")
                        .expect("cfg filename");
                    let body = extract_single_quoted_after(script, "printf '%s' ")
                        .expect("quoted cfg body");
                    *self.last_written_ssh_cfg.lock().unwrap() = Some(body.clone());
                    self.home.lock().unwrap().insert(name, body);
                    return Ok(ok_capture(String::new()));
                }

                if script.starts_with("# zt-op: remove-home-temp\n") {
                    if let Some(name) = extract_home_filename(script, ".zeeterm-direct-") {
                        self.home.lock().unwrap().remove(&name);
                    }
                    return Ok(ok_capture(String::new()));
                }

                if script.starts_with("# zt-op: ssh-g\n") {
                    let cfg_name = extract_home_filename(script, ".zeeterm-direct-ssh-")
                        .expect("ssh -F must reference temp config");
                    assert!(
                        self.home.lock().unwrap().contains_key(&cfg_name),
                        "ssh -G 调用时临时配置文件必须已写入"
                    );
                    let host = extract_single_quoted_after(script, "-G -- ").expect("ssh -G host");
                    if let Some(res) = self.ssh_g_by_host.lock().unwrap().get(&host).cloned() {
                        return match res {
                            Ok(stdout) => Ok(ok_capture(stdout)),
                            Err(stderr) => Ok(err_capture(255, stderr)),
                        };
                    }
                    return Ok(ok_capture(format!("hostname {host}\nproxycommand none\n")));
                }

                if script.starts_with("# zt-op: ssh-probe\n") {
                    self.ssh_probe_calls.fetch_add(1, Ordering::SeqCst);
                    let cfg_name = extract_home_filename(script, ".zeeterm-direct-ssh-")
                        .expect("ssh probe must use -F temp config");
                    assert!(
                        self.home.lock().unwrap().contains_key(&cfg_name),
                        "ssh 探测时临时配置文件必须存在"
                    );
                    let token_name = extract_home_filename(script, ".zeeterm-direct-id-")
                        .expect("token filename in probe");
                    let user = extract_single_quoted_after(script, " -l ").expect("ssh -l user");
                    let host = extract_single_quoted_after(script, " -- ").expect("ssh -- host");
                    let port: u16 = script
                        .split(" -p ")
                        .nth(1)
                        .and_then(|s| s.split_whitespace().next())
                        .and_then(|p| p.parse().ok())
                        .expect("ssh -p port");

                    let outcome = self
                        .ssh_routes
                        .lock()
                        .unwrap()
                        .get(&(user, host, port))
                        .cloned()
                        .unwrap_or_else(|| {
                            SshOutcome::FailStderr(
                                "ssh: connect to host: Connection refused".to_owned(),
                            )
                        });

                    return match outcome {
                        SshOutcome::ConnectTo {
                            home,
                            boot_id,
                            has_rsync,
                        } => {
                            let tok = home
                                .lock()
                                .unwrap()
                                .get(&token_name)
                                .cloned()
                                .unwrap_or_default();
                            Ok(ok_capture(format!(
                                "REMOTE_TOKEN={tok}\nREMOTE_BOOT_ID={boot_id}\nREMOTE_RSYNC={}\n",
                                usize::from(has_rsync)
                            )))
                        }
                        SshOutcome::FailStderr(stderr) => Ok(err_capture(255, stderr)),
                        SshOutcome::DelayThenStderr(delay, stderr) => {
                            let start = Instant::now();
                            while start.elapsed() < delay {
                                if cancel.load(Ordering::SeqCst) {
                                    return Ok(ExecCapture {
                                        stdout: String::new(),
                                        stderr: String::new(),
                                        stdout_truncated_bytes: 0,
                                        stderr_truncated_bytes: 0,
                                        exit_code: None,
                                        timed_out: false,
                                        cancelled: true,
                                        duration_ms: start.elapsed().as_millis() as u64,
                                    });
                                }
                                if start.elapsed() >= wait {
                                    return Ok(ExecCapture {
                                        stdout: String::new(),
                                        stderr: String::new(),
                                        stdout_truncated_bytes: 0,
                                        stderr_truncated_bytes: 0,
                                        exit_code: None,
                                        timed_out: true,
                                        cancelled: false,
                                        duration_ms: start.elapsed().as_millis() as u64,
                                    });
                                }
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                            if delay >= wait {
                                Ok(ExecCapture {
                                    stdout: String::new(),
                                    stderr: String::new(),
                                    stdout_truncated_bytes: 0,
                                    stderr_truncated_bytes: 0,
                                    exit_code: None,
                                    timed_out: true,
                                    cancelled: false,
                                    duration_ms: wait.as_millis() as u64,
                                })
                            } else {
                                Ok(err_capture(255, stderr))
                            }
                        }
                    };
                }

                panic!("unexpected script in FakeHost: {script}");
            })
        }
    }

    fn spec(label: &str, host: &str, port: u16, user: &str) -> DirectEndpointSpec {
        DirectEndpointSpec {
            label: label.to_owned(),
            saved_host: host.to_owned(),
            saved_port: port,
            username: user.to_owned(),
        }
    }

    #[test]
    fn temp_ssh_config_places_all_ten_security_directives_before_includes() {
        let cfg = build_temp_ssh_config();
        let lines: Vec<&str> = cfg.lines().collect();
        let expected_prefix = [
            "BatchMode yes",
            "StrictHostKeyChecking yes",
            "ConnectTimeout 10",
            "ForwardAgent no",
            "ClearAllForwardings yes",
            "UpdateHostKeys no",
            "PermitLocalCommand no",
            "ControlMaster no",
            "ControlPath none",
            "CheckHostIP no",
            "ServerAliveInterval 15",
            "ServerAliveCountMax 3",
            "Include ~/.ssh/config",
            "Include /etc/ssh/ssh_config",
        ];
        assert_eq!(lines, expected_prefix);
        assert!(!cfg.contains("accept-new"));
    }

    #[test]
    fn address_and_username_whitelist_rejects_leading_dash_and_supports_ipv6() {
        // 严禁 '-' 开头
        for bad_addr in [
            "-oProxyCommand=evil",
            "-V",
            "[-oEvil]",
            "bad host",
            "a;b",
            "fe80::1%eth0",
        ] {
            let err = validate_address("srv-b", bad_addr).unwrap_err();
            assert_eq!(err.key(), rk::DIRECT_UNSAFE_ENDPOINT, "{bad_addr}");
        }
        for bad_user in ["-oProxyCommand=evil", "-l", "ops user", "ops;id", "", "."] {
            let err = validate_username("srv-b", bad_user).unwrap_err();
            assert_eq!(err.key(), rk::DIRECT_UNSAFE_ENDPOINT, "{bad_user}");
        }

        // IPv6：带括号和不带括号都能识别，给 ssh 传裸地址、给 rsync 包方括号
        let v6_a = validate_address("srv-b", "[2001:db8::42]").unwrap();
        let v6_b = validate_address("srv-b", "2001:db8::42").unwrap();
        assert_eq!(v6_a, v6_b);
        assert!(v6_a.is_ipv6());
        assert_eq!(v6_a.ssh_host(), "2001:db8::42");
        assert_eq!(v6_a.rsync_host(), "[2001:db8::42]");
        assert_eq!(v6_a.display_host_port(2222), "[2001:db8::42]:2222");

        // 双栈 sshd 常见的 ::ffff:10.20.30.40 自动还原为 IPv4
        let mapped = validate_address("srv-b", "::ffff:10.20.30.40").unwrap();
        assert!(!mapped.is_ipv6());
        assert_eq!(mapped.ssh_host(), "10.20.30.40");
        assert_eq!(mapped.rsync_host(), "10.20.30.40");

        // 候选地址：内网 $SSH_CONNECTION 排在保存地址之前，回环地址自动过滤
        let list = candidate_endpoints(
            "srv-b",
            "198.51.100.20",
            2222,
            Some("203.0.113.5 51422 10.10.0.20 22"),
        )
        .unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].display_target(), "10.10.0.20:22");
        assert!(list[0].from_ssh_connection);
        assert_eq!(list[1].display_target(), "198.51.100.20:2222");
        assert!(!list[1].from_ssh_connection);

        let loop_filtered = candidate_endpoints(
            "srv-b",
            "198.51.100.20",
            22,
            Some("127.0.0.1 50000 127.0.0.1 22"),
        )
        .unwrap();
        assert_eq!(loop_filtered.len(), 1);
        assert_eq!(loop_filtered[0].display_target(), "198.51.100.20:22");
    }

    #[tokio::test]
    async fn direction_prefers_push_and_falls_back_to_pull_over_ipv6() {
        let cancel = AtomicBool::new(false);
        let a = FakeHost::linux(
            "ops@a:22",
            "boot-aaaa-1111",
            Some("203.0.113.1 40000 2001:db8::a 2200"),
        );
        let b = FakeHost::linux(
            "ops@b:22",
            "boot-bbbb-2222",
            Some("203.0.113.1 40001 10.0.0.2 22"),
        );
        let spec_a = spec("srv-a", "[2001:db8::aa]", 22, "ops");
        let spec_b = spec("srv-b", "198.51.100.2", 22, "ops");

        // A 推 B 不通（无免密），但 B 拉 A 通过 A 的内网 IPv6 地址能通
        a.fail_ssh_to(
            "ops",
            "10.0.0.2",
            22,
            "ops@10.0.0.2: Permission denied (publickey).",
        );
        a.fail_ssh_to(
            "ops",
            "198.51.100.2",
            22,
            "ops@198.51.100.2: Permission denied (publickey).",
        );
        b.allow_ssh_to("ops", "2001:db8::a", 2200, &a);

        let outcome = probe_direct_route(a.as_ref(), &spec_a, b.as_ref(), &spec_b, &cancel).await;
        match outcome {
            DirectProbeOutcome::Available(route) => {
                assert_eq!(route.direction, DirectDirection::Pull);
                assert_eq!(route.peer_address.ssh_host(), "2001:db8::a");
                assert_eq!(route.peer_address.rsync_host(), "[2001:db8::a]");
                assert_eq!(route.peer_port, 2200);
                assert!(route.from_ssh_connection);
            }
            other => panic!("expected Pull route, got {other:?}"),
        }
        assert!(a.remaining_temp_files().is_empty());
        assert!(b.remaining_temp_files().is_empty());
    }

    #[tokio::test]
    async fn proxy_command_on_target_or_jump_hop_is_rejected_while_pure_proxy_jump_passes() {
        let cancel = AtomicBool::new(false);
        let a = FakeHost::linux("ops@a:22", "boot-a", None);
        let b = FakeHost::linux("ops@b:22", "boot-b", None);
        let spec_a = spec("srv-a", "198.51.100.1", 22, "ops");
        let spec_b = spec("srv-b", "198.51.100.2", 22, "ops");
        a.allow_ssh_to("ops", "198.51.100.2", 22, &b);

        // 1. 纯两级 ProxyJump（每一跳都没有 ProxyCommand）：允许通过
        a.set_ssh_g(
            "198.51.100.2",
            "hostname 198.51.100.2\nproxyjump jump1,ops@jump2:2222\nproxycommand none\n",
        );
        a.set_ssh_g("jump1", "hostname 10.1.0.1\nproxycommand none\n");
        a.set_ssh_g("jump2", "hostname 10.1.0.2\nproxycommand none\n");
        let ok = probe_direct_route(a.as_ref(), &spec_a, b.as_ref(), &spec_b, &cancel).await;
        assert!(matches!(ok, DirectProbeOutcome::Available(_)), "{ok:?}");

        // 2. 第二级跳板机配置了 ProxyCommand：必须被递归 ssh -G 抓出来并拒绝！
        a.set_ssh_g(
            "jump2",
            "hostname 10.1.0.2\nproxycommand ssh -W %h:%p legacy-bastion\n",
        );
        let blocked = probe_direct_route(a.as_ref(), &spec_a, b.as_ref(), &spec_b, &cancel).await;
        match blocked {
            DirectProbeOutcome::Unavailable(report) => {
                assert_eq!(
                    report.push_attempts[0].reason.key(),
                    rk::DIRECT_PROXY_COMMAND
                );
            }
            other => panic!("expected ProxyCommand rejection, got {other:?}"),
        }
        assert!(a.remaining_temp_files().is_empty());
        assert!(b.remaining_temp_files().is_empty());
    }

    #[tokio::test]
    async fn shared_home_directory_with_different_boot_id_is_rejected() {
        let cancel = AtomicBool::new(false);
        let a = FakeHost::linux("ops@a:22", "boot-a", None);
        let b = FakeHost::linux(
            "ops@b:22",
            "boot-real-b",
            Some("192.0.2.1 5555 10.0.0.9 22"),
        );
        // 另一台内网重名机器 C：与 B 挂载了同一个 NFS 家目录（能读到一模一样的随机 token 文件），但 boot_id 不同！
        let impostor_c = FakeHost {
            key: "ops@c:22".to_owned(),
            epoch: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            os: "Linux".to_owned(),
            has_ssh: true,
            has_rsync: true,
            has_ln_t: true,
            rsync_version_line: "rsync  version 3.5.0  protocol version 32".to_owned(),
            boot_id: Some("boot-impostor-c".to_owned()),
            ssh_connection: None,
            home: Arc::clone(&b.home),
            ssh_g_by_host: Mutex::new(HashMap::new()),
            ssh_routes: Mutex::new(HashMap::new()),
            prereq_calls: AtomicUsize::new(0),
            ssh_probe_calls: AtomicUsize::new(0),
            write_token_calls: AtomicUsize::new(0),
            last_written_ssh_cfg: Mutex::new(None),
        };
        // A 连内网 10.0.0.9:22 实际连到了 impostor_c；公网地址也不通
        a.allow_ssh_to("ops", "10.0.0.9", 22, &impostor_c);
        a.fail_ssh_to("ops", "198.51.100.2", 22, "Connection refused");

        let spec_a = spec("srv-a", "198.51.100.1", 22, "ops");
        let spec_b = spec("srv-b", "198.51.100.2", 22, "ops");

        let outcome = probe_direct_route(a.as_ref(), &spec_a, b.as_ref(), &spec_b, &cancel).await;
        match outcome {
            DirectProbeOutcome::Unavailable(report) => {
                assert_eq!(
                    report.push_attempts[0].reason.key(),
                    rk::DIRECT_IDENTITY_MISMATCH
                );
                assert_eq!(
                    report.push_attempts[1].reason.key(),
                    rk::DIRECT_CONNECTION_REFUSED
                );
            }
            other => panic!("expected identity mismatch, got {other:?}"),
        }
        assert!(a.remaining_temp_files().is_empty());
        assert!(b.remaining_temp_files().is_empty());
    }

    #[tokio::test]
    async fn every_prerequisite_and_ssh_failure_reason_is_classified_distinctly() {
        let addr = validate_address("srv-b", "198.51.100.2").unwrap();

        let unconfirmed = classify_ssh_probe_error(
            "srv-a",
            &addr,
            2222,
            "ops",
            "No ED25519 host key is known for [198.51.100.2]:2222 and you have requested strict checking.\r\nHost key verification failed.",
        );
        assert_eq!(unconfirmed.key(), rk::DIRECT_HOST_KEY_UNCONFIRMED);
        assert!(unconfirmed.zh().contains("ssh -p 2222 ops@198.51.100.2"));

        let changed = classify_ssh_probe_error(
            "srv-a",
            &addr,
            22,
            "ops",
            "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nOffending ED25519 key in /home/ops/.ssh/known_hosts:3\nHost key verification failed.",
        );
        assert_eq!(changed.key(), rk::DIRECT_HOST_KEY_CHANGED);

        let auth = classify_ssh_probe_error(
            "srv-a",
            &addr,
            22,
            "ops",
            "ops@198.51.100.2: Permission denied (publickey,password).",
        );
        assert_eq!(auth.key(), rk::DIRECT_AUTH_FAILED);

        let dns = classify_ssh_probe_error(
            "srv-a",
            &addr,
            22,
            "ops",
            "ssh: Could not resolve hostname bad.internal: Name or service not known",
        );
        assert_eq!(dns.key(), rk::DIRECT_DNS_FAILED);

        let refused = classify_ssh_probe_error(
            "srv-a",
            &addr,
            22,
            "ops",
            "ssh: connect to host 198.51.100.2 port 22: Connection refused",
        );
        assert_eq!(refused.key(), rk::DIRECT_CONNECTION_REFUSED);

        let timed_out = classify_ssh_probe_error(
            "srv-a",
            &addr,
            22,
            "ops",
            "ssh: connect to host 198.51.100.2 port 22: Connection timed out",
        );
        assert_eq!(timed_out.key(), rk::DIRECT_CONNECT_TIMEOUT);

        let net = classify_ssh_probe_error(
            "srv-a",
            &addr,
            22,
            "ops",
            "ssh: connect to host 198.51.100.2 port 22: No route to host",
        );
        assert_eq!(net.key(), rk::DIRECT_NETWORK_UNREACHABLE);

        // 主机前置条件：非 Linux、缺 ssh、缺 rsync、rsync < 3.1、无 boot_id
        let cancel = AtomicBool::new(false);
        let spec_a = spec("srv-a", "198.51.100.1", 22, "ops");
        let spec_b = spec("srv-b", "198.51.100.2", 22, "ops");
        let ok_b = FakeHost::linux("ops@b:22", "boot-b", None);

        let mac_a = Arc::new(FakeHost {
            os: "Darwin".to_owned(),
            ..FakeHost {
                key: "ops@a:22".to_owned(),
                epoch: AtomicU64::new(1),
                closed: AtomicBool::new(false),
                os: "Darwin".to_owned(),
                has_ssh: true,
                has_rsync: true,
                has_ln_t: true,
                rsync_version_line: "rsync  version 3.5.0  protocol version 32".to_owned(),
                boot_id: Some("boot-a".to_owned()),
                ssh_connection: None,
                home: Arc::new(Mutex::new(HashMap::new())),
                ssh_g_by_host: Mutex::new(HashMap::new()),
                ssh_routes: Mutex::new(HashMap::new()),
                prereq_calls: AtomicUsize::new(0),
                ssh_probe_calls: AtomicUsize::new(0),
                write_token_calls: AtomicUsize::new(0),
                last_written_ssh_cfg: Mutex::new(None),
            }
        });
        if let DirectProbeOutcome::Unavailable(rep) =
            probe_direct_route(mac_a.as_ref(), &spec_a, ok_b.as_ref(), &spec_b, &cancel).await
        {
            assert_eq!(rep.push_attempts[0].reason.key(), rk::DIRECT_NOT_LINUX);
            assert_eq!(rep.pull_attempts[0].reason.key(), rk::DIRECT_NOT_LINUX);
        } else {
            panic!("Darwin should be rejected");
        }

        let old_rsync_a = Arc::new(FakeHost {
            key: "ops@a:22".to_owned(),
            epoch: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            os: "Linux".to_owned(),
            has_ssh: true,
            has_rsync: true,
            has_ln_t: true,
            rsync_version_line: "rsync  version 3.0.9  protocol version 30".to_owned(),
            boot_id: Some("boot-a".to_owned()),
            ssh_connection: None,
            home: Arc::new(Mutex::new(HashMap::new())),
            ssh_g_by_host: Mutex::new(HashMap::new()),
            ssh_routes: Mutex::new(HashMap::new()),
            prereq_calls: AtomicUsize::new(0),
            ssh_probe_calls: AtomicUsize::new(0),
            write_token_calls: AtomicUsize::new(0),
            last_written_ssh_cfg: Mutex::new(None),
        });
        if let DirectProbeOutcome::Unavailable(rep) = probe_direct_route(
            old_rsync_a.as_ref(),
            &spec_a,
            ok_b.as_ref(),
            &spec_b,
            &cancel,
        )
        .await
        {
            assert_eq!(rep.push_attempts[0].reason.key(), rk::DIRECT_RSYNC_TOO_OLD);
        } else {
            panic!("rsync 3.0.9 should be rejected");
        }

        // H17：对方的 ln 不支持 -T 时必须在探测阶段拒绝并写明原因
        let ok_a = FakeHost::linux("ops@a:22", "boot-a", None);
        let no_ln_t_b = Arc::new(FakeHost {
            key: "ops@b:22".to_owned(),
            epoch: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            os: "Linux".to_owned(),
            has_ssh: true,
            has_rsync: true,
            has_ln_t: false,
            rsync_version_line: "rsync  version 3.5.0  protocol version 32".to_owned(),
            boot_id: Some("boot-b".to_owned()),
            ssh_connection: None,
            home: Arc::new(Mutex::new(HashMap::new())),
            ssh_g_by_host: Mutex::new(HashMap::new()),
            ssh_routes: Mutex::new(HashMap::new()),
            prereq_calls: AtomicUsize::new(0),
            ssh_probe_calls: AtomicUsize::new(0),
            write_token_calls: AtomicUsize::new(0),
            last_written_ssh_cfg: Mutex::new(None),
        });
        if let DirectProbeOutcome::Unavailable(rep) =
            probe_direct_route(ok_a.as_ref(), &spec_a, no_ln_t_b.as_ref(), &spec_b, &cancel).await
        {
            assert_eq!(rep.push_attempts[0].reason.key(), rk::DIRECT_NO_LN_T);
            assert!(rep.push_attempts[0].reason.zh().contains("ln"));
            assert!(rep.push_attempts[0].reason.zh().contains("-T"));
        } else {
            panic!("missing ln -T support on target should be rejected");
        }
    }

    #[tokio::test]
    async fn total_budget_stops_early_and_marks_untried_candidates_not_checked() {
        let cancel = AtomicBool::new(false);
        let a = FakeHost::linux("ops@a:22", "boot-a", Some("192.0.2.1 1000 10.0.0.1 22"));
        let b = FakeHost::linux("ops@b:22", "boot-b", Some("192.0.2.1 1001 10.0.0.2 22"));
        let spec_a = spec("srv-a", "198.51.100.1", 22, "ops");
        let spec_b = spec("srv-b", "198.51.100.2", 22, "ops");

        // 第一个候选地址就会卡满整个 120ms 总截止时间，后面的候选地址和反方向都应停下并标为「未检测」。
        a.slow_ssh_to("ops", "10.0.0.2", 22, Duration::from_millis(500), "timeout");

        let started = Instant::now();
        let outcome = probe_direct_route_with_budget(
            a.as_ref(),
            &spec_a,
            b.as_ref(),
            &spec_b,
            Duration::from_millis(120),
            &cancel,
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(2));
        match outcome {
            DirectProbeOutcome::Unavailable(report) => {
                assert_eq!(report.push_attempts.len(), 2);
                assert_eq!(
                    report.push_attempts[0].reason.key(),
                    rk::DIRECT_PROBE_TIMEOUT
                );
                assert_eq!(report.push_attempts[1].reason.key(), rk::DIRECT_NOT_CHECKED);
                assert!(report
                    .pull_attempts
                    .iter()
                    .all(|item| item.reason.key() == rk::DIRECT_NOT_CHECKED));
            }
            other => panic!("expected budget timeout report, got {other:?}"),
        }
        assert!(a.remaining_temp_files().is_empty());
        assert!(b.remaining_temp_files().is_empty());
    }

    #[tokio::test]
    async fn cache_skips_direction_search_but_always_reruns_identity_confirmation_and_invalidates_on_reconnect(
    ) {
        let cancel = AtomicBool::new(false);
        let cache = DirectRouteCache::new();
        let a = FakeHost::linux("ops@a:22", "boot-a", None);
        let b = FakeHost::linux("ops@b:22", "boot-b", None);
        let spec_a = spec("srv-a", "198.51.100.1", 22, "ops");
        let spec_b = spec("srv-b", "198.51.100.2", 22, "ops");

        // A 推 B 不通，B 拉 A 能通
        a.fail_ssh_to("ops", "198.51.100.2", 22, "Permission denied (publickey).");
        b.allow_ssh_to("ops", "198.51.100.1", 22, &a);

        // 第一次：未命中缓存，做前置探测 + A 推 B 试探 + B 拉 A 试探
        let first = resolve_direct_route(
            &cache,
            a.as_ref(),
            &spec_a,
            b.as_ref(),
            &spec_b,
            DIRECT_PROBE_BUDGET,
            &cancel,
        )
        .await;
        assert!(matches!(
            first,
            DirectProbeOutcome::Available(DirectRoute {
                direction: DirectDirection::Pull,
                ..
            })
        ));
        assert_eq!(a.prereq_calls.load(Ordering::SeqCst), 1);
        assert_eq!(a.ssh_probe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(b.ssh_probe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(a.write_token_calls.load(Ordering::SeqCst), 1);

        // 第二次：命中缓存！跳过前置检查与 A 推 B 试探，但 B 拉 A 的 token + boot_id 身份确认必须重做一次！
        let second = resolve_direct_route(
            &cache,
            a.as_ref(),
            &spec_a,
            b.as_ref(),
            &spec_b,
            DIRECT_PROBE_BUDGET,
            &cancel,
        )
        .await;
        assert!(matches!(second, DirectProbeOutcome::Available(_)));
        assert_eq!(
            a.prereq_calls.load(Ordering::SeqCst),
            1,
            "命中缓存应跳过主机前置探测"
        );
        assert_eq!(
            a.ssh_probe_calls.load(Ordering::SeqCst),
            1,
            "命中缓存应跳过失败方向的试探"
        );
        assert_eq!(
            a.write_token_calls.load(Ordering::SeqCst),
            2,
            "命中缓存仍必须重做对端随机 token + boot_id 身份确认"
        );
        assert_eq!(b.ssh_probe_calls.load(Ordering::SeqCst), 2);

        // 任一端断线重连（connection_epoch 变化）：旧缓存自动失效，重新走完整检测
        b.simulate_reconnect();
        let third = resolve_direct_route(
            &cache,
            a.as_ref(),
            &spec_a,
            b.as_ref(),
            &spec_b,
            DIRECT_PROBE_BUDGET,
            &cancel,
        )
        .await;
        assert!(matches!(third, DirectProbeOutcome::Available(_)));
        assert_eq!(a.prereq_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn mid_flight_cancellation_stops_promptly_and_cleans_up_both_hosts() {
        let cancel = Arc::new(AtomicBool::new(false));
        let a = FakeHost::linux("ops@a:22", "boot-a", None);
        let b = FakeHost::linux("ops@b:22", "boot-b", None);
        let spec_a = spec("srv-a", "198.51.100.1", 22, "ops");
        let spec_b = spec("srv-b", "198.51.100.2", 22, "ops");

        a.slow_ssh_to("ops", "198.51.100.2", 22, Duration::from_secs(5), "timeout");

        let cancel_trigger = Arc::clone(&cancel);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel_trigger.store(true, Ordering::SeqCst);
        });

        let started = Instant::now();
        let outcome =
            probe_direct_route(a.as_ref(), &spec_a, b.as_ref(), &spec_b, cancel.as_ref()).await;
        assert_eq!(outcome, DirectProbeOutcome::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(a.remaining_temp_files().is_empty());
        assert!(b.remaining_temp_files().is_empty());
    }
}
