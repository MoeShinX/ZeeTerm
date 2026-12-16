// Adapted from Netcatty electron/bridges/ai/sessionShellKind.cjs and
// lib/localShellRules.json (remote login-shell probe, probe output parsing and
// the shell-name rules), rewritten in Rust for Z-SSH.
//! 远端 shell 类型探测（AI-2d 1.3）。
//!
//! 在终端里执行 AI 命令要靠 POSIX 包装脚本；把 bash 的包装脚本敲进 fish /
//! PowerShell / cmd 里会一直等不到结束标记，直到超时（Netcatty issue #1854 /
//! #2959）。所以每个会话在**第一次**需要在终端里执行之前，用后台 exec 通道
//! 静默探测一次远端登录 shell，结果缓存在
//! [`TerminalState`](crate::ai::pty::TerminalState) 里。
//!
//! 参考实现里还有 Windows OpenSSH 的 `reg query DefaultShell` 分支和
//! PowerShell / cmd 的包装脚本；ZeeTerm 只在 POSIX shell 上就地执行，Windows
//! 那一支的结果同样是"走后台"，所以这里只保留 POSIX 探针：认不出（包括
//! Windows、乱码、探测失败）一律 `None` → `Other` → 后台通道。

use std::time::Duration;

/// 探针输出里登录 shell 路径那一行的标记前缀。
pub const SHELL_PROBE_MARKER: &str = "__ZEETERM_SHELL_KIND__:";
/// 探测超时（和 Netcatty 的 `DEFAULT_PROBE_TIMEOUT_MS` 一致）。
pub const SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 远端 shell 的类型（只关心能不能跑 POSIX 包装脚本）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    /// 还没探测过：不知道远端 shell 是什么，不能就地执行。
    Unknown,
    /// 可识别的 POSIX shell（bash / zsh / sh / dash / ash / ksh）：能在终端里执行。
    Posix,
    /// fish：包装脚本不兼容，走后台。
    Fish,
    /// Windows 的 cmd / PowerShell，或者探测不出 / 认不出的 shell：走后台。
    Other,
}

/// 从 shell 可执行文件名（`bash`、`/bin/zsh`、`powershell.exe`…）判断类型。
///
/// 规则对齐 Netcatty 的 `localShellRules.json`；认不出来返回 `None`。
pub fn classify_shell_name(name: &str) -> Option<ShellKind> {
    let stem = shell_stem(name)?;
    match stem.as_str() {
        "sh" | "bash" | "dash" | "ash" | "zsh" | "ksh" | "mksh" => Some(ShellKind::Posix),
        "fish" => Some(ShellKind::Fish),
        "powershell" | "pwsh" | "cmd" => Some(ShellKind::Other),
        _ => None,
    }
}

/// shell 路径 / 可执行文件名 -> 小写的名字（去掉目录、登录 shell 的前导 `-`、`.exe`）；空的返回 `None`。
fn shell_stem(name: &str) -> Option<String> {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .trim_start_matches('-')
        .trim()
        .to_ascii_lowercase();
    if base.is_empty() {
        return None;
    }
    Some(base.strip_suffix(".exe").unwrap_or(&base).to_owned())
}

/// 登录 shell 的细分：Shell 集成脚本只有 Bash / Zsh 两种，要把这两个单独认出来
/// （[`ShellKind::Posix`] 把 bash、zsh、dash 等合在一起，AI 那边只关心"能不能跑 POSIX 包装脚本"，不要改它）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginShell {
    Bash,
    Zsh,
    /// 认得出路径、但不是 bash / zsh（sh、dash、fish、nu、PowerShell……）。
    Other,
}

/// 往终端输入交互命令（例如文件面板「在终端中打开」的 `cd`、清行前缀）时需要区分的远端 shell 类型。
///
/// 和 [`ShellKind`] 分开定义：AI 助手只关心能不能跑 POSIX 包装脚本，继续沿用 [`ShellKind`] 不变；
/// 这里把 PowerShell 和 cmd 也区分出来，方便生成各自正确的路径引号和清行前缀。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractiveShell {
    /// bash / zsh / sh / dash / ash / ksh / mksh。
    Posix,
    /// fish（单引号内 `\` 是转义符，与 POSIX 单引号规则不同）。
    Fish,
    /// PowerShell（`windows = true` 表示确认是 Windows 远端的 Windows PowerShell / pwsh，
    /// `windows = false` 表示 Linux / macOS 上通过 POSIX 探针识别到的 `pwsh`）。
    PowerShell { windows: bool },
    /// Windows `cmd.exe`。
    Cmd,
    /// 未知或未探测到的 shell（调用方按 POSIX 处理）。
    Unknown,
}

impl InteractiveShell {
    /// 从已有的 AI 侧 [`ShellKind`] 映射；`Other` 在那边把 PowerShell / cmd 和其它 shell
    /// 合并了，无法直接细分，因此退回 [`Self::Unknown`]。
    pub fn from_shell_kind(kind: ShellKind) -> Self {
        match kind {
            ShellKind::Posix => Self::Posix,
            ShellKind::Fish => Self::Fish,
            ShellKind::Unknown | ShellKind::Other => Self::Unknown,
        }
    }
}

/// 从 shell 可执行文件名 / 路径判断 [`InteractiveShell`]，并显式指定是否为 Windows 远端。
pub fn classify_interactive_shell_on(name: &str, windows: bool) -> InteractiveShell {
    let Some(stem) = shell_stem(name) else {
        return InteractiveShell::Unknown;
    };
    match stem.as_str() {
        "sh" | "bash" | "dash" | "ash" | "zsh" | "ksh" | "mksh" => InteractiveShell::Posix,
        "fish" => InteractiveShell::Fish,
        "powershell" | "pwsh" => InteractiveShell::PowerShell { windows },
        "cmd" => InteractiveShell::Cmd,
        _ => InteractiveShell::Unknown,
    }
}

/// 从 shell 可执行文件名 / 路径判断 [`InteractiveShell`]（按路径特征推断是否 Windows 远端）。
pub fn classify_interactive_shell(name: &str) -> InteractiveShell {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    let looks_windows = trimmed.contains('\\')
        || lower.ends_with(".exe")
        || (trimmed.len() >= 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':');
    classify_interactive_shell_on(trimmed, looks_windows)
}

/// 登录 shell 的路径 -> 细分。只有名字明确是 `bash` / `zsh` 才算，`rbash`、`sh` 这类一律 `Other`。
pub fn classify_login_shell(path: &str) -> LoginShell {
    match shell_stem(path).as_deref() {
        Some("bash") => LoginShell::Bash,
        Some("zsh") => LoginShell::Zsh,
        _ => LoginShell::Other,
    }
}

/// 探测命令：强制 POSIX `sh` 执行（登录 shell 是 fish / zsh 也能跑），打印登录
/// shell 的路径。用 `getent` 拿 passwd 里的登录 shell，拿不到退到 `$SHELL`。
pub fn build_shell_probe_command() -> String {
    format!(
        "exec sh -c 'SH=\"$(getent passwd \"$(id -un)\" 2>/dev/null | cut -d: -f7)\"; \
         [ -n \"$SH\" ] || SH=\"${{SHELL:-}}\"; printf \"{SHELL_PROBE_MARKER}%s\\n\" \"$SH\"'"
    )
}

/// Windows OpenSSH 默认 shell 探测（第一阶段）：查注册表 `HKLM\SOFTWARE\OpenSSH\DefaultShell`。
/// 在 cmd 和 PowerShell 下都能直接执行；未配置（即使用默认 `cmd.exe`）或非 Windows 主机会返回失败。
pub fn build_windows_default_shell_probe_command() -> &'static str {
    r#"reg query "HKLM\SOFTWARE\OpenSSH" /v DefaultShell"#
}

/// Windows OpenSSH 兜底探测（第二阶段）：未配置 `DefaultShell` 时检查 `cmd.exe` 的 `%COMSPEC%`。
/// 在 Windows 下会打印 `__ZEETERM_SHELL_KIND__:C:\Windows\system32\cmd.exe`；在 Unix 上 `cmd` 不存在。
pub fn build_windows_comspec_probe_command() -> String {
    format!("cmd /c echo {SHELL_PROBE_MARKER}%COMSPEC%")
}

/// 解析探测命令的输出；认不出来（空输出、乱码、路径都不认识）返回 `None`。
pub fn parse_shell_probe_output(stdout: &str) -> Option<ShellKind> {
    for line in stdout.replace('\r', "").lines() {
        let Some(path) = line.trim().strip_prefix(SHELL_PROBE_MARKER) else {
            continue;
        };
        if let Some(kind) = classify_shell_name(path) {
            return Some(kind);
        }
    }
    None
}

/// 解析 POSIX 探针（`exec sh -c ...`）的输出为 [`InteractiveShell`]。
///
/// 通过 POSIX 探针识别到的 `pwsh` 属于非 Windows（Linux / macOS）远端（`windows: false`），
/// 清行发 `Ctrl+K Ctrl+U` 而非 `Esc`（PSReadLine 在非 Windows 默认 Emacs 模式下 `Esc` 是 Meta 前缀）。
pub fn parse_interactive_shell_probe_output(stdout: &str) -> Option<InteractiveShell> {
    parse_marker_probe_output(stdout, false)
}

/// 解析 Windows `%COMSPEC%` 探针的输出为 [`InteractiveShell`]（确认是 Windows 远端）。
pub fn parse_windows_comspec_probe_output(stdout: &str) -> Option<InteractiveShell> {
    parse_marker_probe_output(stdout, true)
}

fn parse_marker_probe_output(stdout: &str, windows: bool) -> Option<InteractiveShell> {
    for line in stdout.replace('\r', "").lines() {
        let Some(path) = line.trim().strip_prefix(SHELL_PROBE_MARKER) else {
            continue;
        };
        let path = path.trim();
        if path.is_empty() || path.contains('%') {
            continue;
        }
        let kind = classify_interactive_shell_on(path, windows);
        if kind != InteractiveShell::Unknown {
            return Some(kind);
        }
    }
    None
}

/// 解析 `reg query "HKLM\SOFTWARE\OpenSSH" /v DefaultShell` 的输出（确认是 Windows 远端）。
///
/// 典型行格式：`    DefaultShell    REG_SZ    C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe`
pub fn parse_windows_default_shell_output(stdout: &str) -> Option<InteractiveShell> {
    for raw_line in stdout.replace('\r', "").lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix("DefaultShell") else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim_start();
        let value = rest
            .strip_prefix("REG_SZ")
            .or_else(|| rest.strip_prefix("REG_EXPAND_SZ"))
            .map(str::trim);
        if let Some(path) = value {
            let kind = classify_interactive_shell_on(path, true);
            if kind != InteractiveShell::Unknown {
                return Some(kind);
            }
        }
    }
    None
}

/// 解析探测命令的输出，细分到 bash / zsh。没有标记行、或路径是空的（getent 和 `$SHELL` 都拿不到）返回 `None`
/// = 没探测到；有路径就一定有结论（认不得的路径是 [`LoginShell::Other`]）。
pub fn parse_login_shell_probe_output(stdout: &str) -> Option<LoginShell> {
    for line in stdout.replace('\r', "").lines() {
        let Some(path) = line.trim().strip_prefix(SHELL_PROBE_MARKER) else {
            continue;
        };
        if shell_stem(path).is_some() {
            return Some(classify_login_shell(path));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_shell_probe_tells_bash_and_zsh_apart_and_everything_else_is_other() {
        let line = |path: &str| format!("{SHELL_PROBE_MARKER}{path}\n");
        let parse = |path: &str| parse_login_shell_probe_output(&line(path));
        assert_eq!(parse("/bin/bash"), Some(LoginShell::Bash));
        assert_eq!(parse("/usr/bin/zsh"), Some(LoginShell::Zsh));
        assert_eq!(parse("-bash"), Some(LoginShell::Bash));
        assert_eq!(parse("/opt/homebrew/bin/zsh"), Some(LoginShell::Zsh));
        // 不是 bash / zsh 的一律 Other：sh、dash、fish、rbash、认不出的 shell、Windows 的 shell。
        for other in [
            "/bin/sh",
            "/bin/dash",
            "/usr/bin/fish",
            "/bin/rbash",
            "/usr/bin/nu",
            "/bin/busybox",
            "powershell.exe",
            "C:\\Windows\\System32\\cmd.exe",
        ] {
            assert_eq!(parse(other), Some(LoginShell::Other), "{other}");
        }
        // 噪声行不影响；CRLF、行首空白都认。
        assert_eq!(
            parse_login_shell_probe_output(&format!(
                "SHELL=/bin/zsh\n  {SHELL_PROBE_MARKER}/bin/bash\r\n"
            )),
            Some(LoginShell::Bash)
        );
        // 没探测到：空输出、没有标记行、标记后路径为空、乱码。
        assert_eq!(parse_login_shell_probe_output(""), None);
        assert_eq!(parse_login_shell_probe_output("SHELL=/bin/bash\n"), None);
        assert_eq!(parse_login_shell_probe_output(&line("")), None);
        assert_eq!(parse_login_shell_probe_output("\u{0}\u{fffd}garbage"), None);
    }

    #[test]
    fn the_ai_side_classification_is_unchanged() {
        // 细分登录 shell 不能动 AI 那边的合并语义：bash / zsh 仍然都是 Posix。
        assert_eq!(classify_shell_name("/bin/bash"), Some(ShellKind::Posix));
        assert_eq!(classify_shell_name("/bin/zsh"), Some(ShellKind::Posix));
        assert_eq!(classify_shell_name("/bin/rbash"), None);
    }

    #[test]
    fn classifies_shell_names() {
        assert_eq!(classify_shell_name("bash"), Some(ShellKind::Posix));
        assert_eq!(classify_shell_name("/bin/zsh"), Some(ShellKind::Posix));
        assert_eq!(classify_shell_name("-bash"), Some(ShellKind::Posix));
        assert_eq!(classify_shell_name("/bin/sh"), Some(ShellKind::Posix));
        assert_eq!(
            classify_shell_name("/bin/busybox"),
            None,
            "busybox 本身不是 shell"
        );
        assert_eq!(classify_shell_name("/bin/ash"), Some(ShellKind::Posix));
        assert_eq!(
            classify_shell_name("/usr/local/bin/fish"),
            Some(ShellKind::Fish)
        );
        assert_eq!(classify_shell_name("fish"), Some(ShellKind::Fish));
        assert_eq!(
            classify_shell_name("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
            Some(ShellKind::Other)
        );
        assert_eq!(classify_shell_name("pwsh.exe"), Some(ShellKind::Other));
        assert_eq!(
            classify_shell_name("C:\\Windows\\System32\\cmd.exe"),
            Some(ShellKind::Other)
        );
        assert_eq!(classify_shell_name("/usr/bin/nu"), None, "认不出的 shell");
        assert_eq!(classify_shell_name(""), None);
        assert_eq!(classify_shell_name("   "), None);
    }

    #[test]
    fn probe_command_is_posix_quoted_and_forces_sh() {
        let command = build_shell_probe_command();
        assert!(
            command.starts_with("exec sh -c '"),
            "要强制 POSIX sh：{command}"
        );
        assert!(command.ends_with('\''), "整段脚本要单引号包住：{command}");
        assert!(command.contains("getent passwd"));
        assert!(command.contains(SHELL_PROBE_MARKER));
        // 外层 shell（可能是 fish）不能看到未加引号的 ${SHELL:-}。
        assert!(command.contains("${SHELL:-}"));
    }

    #[test]
    fn parses_probe_output() {
        let line = |path: &str| format!("{SHELL_PROBE_MARKER}{path}");
        assert_eq!(
            parse_shell_probe_output(&format!("\n{}\n", line("/bin/bash"))),
            Some(ShellKind::Posix)
        );
        assert_eq!(
            parse_shell_probe_output(&format!("  {}\r\n", line("/usr/bin/zsh"))),
            Some(ShellKind::Posix),
            "允许行首空白 + CRLF"
        );
        assert_eq!(
            parse_shell_probe_output(&format!("SHELL=/bin/bash\n{}\n", line("/bin/sh"))),
            Some(ShellKind::Posix),
            "噪声行不影响"
        );
        assert_eq!(
            parse_shell_probe_output(&format!("{}\n", line("/bin/ash"))),
            Some(ShellKind::Posix),
            "BusyBox ash"
        );
        assert_eq!(
            parse_shell_probe_output(&format!("{}\n", line("/usr/local/bin/fish"))),
            Some(ShellKind::Fish)
        );
        assert_eq!(
            parse_shell_probe_output(&format!("{}\n", line("C:\\Windows\\System32\\cmd.exe"))),
            Some(ShellKind::Other),
            "Windows 的默认 shell 认得出但只走后台"
        );
        assert_eq!(
            parse_shell_probe_output(&format!("{}\n", line("powershell.exe"))),
            Some(ShellKind::Other)
        );
        // 乱码 / 没有标记行 / 空输出：什么都认不出。
        assert_eq!(
            parse_shell_probe_output("\u{0}\u{fffd}garbage binary"),
            None
        );
        assert_eq!(parse_shell_probe_output("SHELL=/bin/bash\n"), None);
        assert_eq!(parse_shell_probe_output("   \n\n"), None);
        assert_eq!(parse_shell_probe_output(""), None);
        // 标记行但没有路径（getent 和 $SHELL 都空）。
        assert_eq!(
            parse_shell_probe_output(&format!("{SHELL_PROBE_MARKER}\n")),
            None
        );
        // 认不出的路径。
        assert_eq!(
            parse_shell_probe_output(&format!("{}\n", line("/usr/bin/nu"))),
            None
        );
    }

    #[test]
    fn interactive_shell_distinguishes_posix_fish_powershell_and_cmd() {
        assert_eq!(
            classify_interactive_shell("/bin/bash"),
            InteractiveShell::Posix
        );
        assert_eq!(
            classify_interactive_shell("/bin/zsh"),
            InteractiveShell::Posix
        );
        assert_eq!(
            classify_interactive_shell("/usr/bin/fish"),
            InteractiveShell::Fish
        );
        assert_eq!(
            classify_interactive_shell("/usr/bin/pwsh"),
            InteractiveShell::PowerShell { windows: false }
        );
        assert_eq!(
            classify_interactive_shell(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
            ),
            InteractiveShell::PowerShell { windows: true }
        );
        assert_eq!(
            classify_interactive_shell(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            InteractiveShell::PowerShell { windows: true }
        );
        assert_eq!(
            classify_interactive_shell(r"C:\Windows\System32\cmd.exe"),
            InteractiveShell::Cmd
        );
        assert_eq!(
            classify_interactive_shell("/usr/bin/nu"),
            InteractiveShell::Unknown
        );
        assert_eq!(classify_interactive_shell(""), InteractiveShell::Unknown);
    }

    #[test]
    fn parses_windows_default_shell_registry_and_comspec_probes() {
        let reg_ps = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\OpenSSH\r\n    DefaultShell    REG_SZ    C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\r\n";
        assert_eq!(
            parse_windows_default_shell_output(reg_ps),
            Some(InteractiveShell::PowerShell { windows: true })
        );
        let reg_pwsh =
            "    DefaultShell    REG_EXPAND_SZ    C:\\Program Files\\PowerShell\\7\\pwsh.exe\n";
        assert_eq!(
            parse_windows_default_shell_output(reg_pwsh),
            Some(InteractiveShell::PowerShell { windows: true })
        );
        // POSIX 探针探到的 Linux / macOS pwsh 标记为非 Windows。
        assert_eq!(
            parse_interactive_shell_probe_output(&format!("{SHELL_PROBE_MARKER}/usr/bin/pwsh\n")),
            Some(InteractiveShell::PowerShell { windows: false })
        );
        let reg_cmd = "    DefaultShell    REG_SZ    C:\\Windows\\System32\\cmd.exe\n";
        assert_eq!(
            parse_windows_default_shell_output(reg_cmd),
            Some(InteractiveShell::Cmd)
        );
        assert_eq!(
            parse_windows_default_shell_output(
                "ERROR: The system was unable to find the specified registry key or value."
            ),
            None
        );
        // COMSPEC 展开成功 -> Cmd；未展开（原样 %COMSPEC%）-> None。
        assert_eq!(
            parse_windows_comspec_probe_output(&format!(
                "{SHELL_PROBE_MARKER}C:\\Windows\\system32\\cmd.exe\r\n"
            )),
            Some(InteractiveShell::Cmd)
        );
        assert_eq!(
            parse_windows_comspec_probe_output(&format!("{SHELL_PROBE_MARKER}%COMSPEC%\n")),
            None
        );
    }
}
