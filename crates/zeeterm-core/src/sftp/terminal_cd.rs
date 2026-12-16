//! 文件面板「在终端中打开此目录」（U75 / issue #7）的纯逻辑：
//!
//! - [`check_can_send`]：判断目标终端此刻是否可以安全发 `cd`（全屏程序 / 运行中命令 / 断开 / 无终端）。
//! - [`build_cd_command`]：按远端 [`InteractiveShell`] 生成带清行前缀和回车的 `cd` 命令，
//!   拒绝空路径和含控制字符的路径。
//!
//! 清行前缀与 AI 助手共用 [`crate::ai::pty::clear_input_prefix`]，不重复维护。

use crate::ai::pty::clear_input_prefix;
use crate::ai::shell_kind::{
    build_shell_probe_command, build_windows_comspec_probe_command,
    build_windows_default_shell_probe_command, parse_interactive_shell_probe_output,
    parse_windows_comspec_probe_output, parse_windows_default_shell_output, InteractiveShell,
    SHELL_PROBE_TIMEOUT,
};
use crate::ssh::Connection;

/// 探测远端交互 shell 类型（供「在终端中打开」生成正确 `cd` 命令与清行前缀）。
///
/// 1. 优先复用 POSIX 登录 shell 探针（Linux / macOS / BSD 一次即可返回 `Posix` 或 `Fish`）；
/// 2. 失败时再试 Windows OpenSSH 的 `HKLM\SOFTWARE\OpenSSH\DefaultShell`（区分 PowerShell / cmd）；
/// 3. 注册表未配置时再试 `cmd /c echo ...%COMSPEC%`（Windows OpenSSH 默认 `cmd.exe`）；
/// 4. 全部认不出时返回 [`InteractiveShell::Unknown`]（调用方按 POSIX 处理）。
pub async fn probe_interactive_shell(connection: &Connection) -> InteractiveShell {
    if let Ok(result) = connection
        .exec_capture(&build_shell_probe_command(), SHELL_PROBE_TIMEOUT, 16 * 1024)
        .await
    {
        if !result.timed_out && !result.cancelled {
            if let Some(kind) = parse_interactive_shell_probe_output(&result.stdout) {
                return kind;
            }
        }
    }

    if let Ok(result) = connection
        .exec_capture(
            build_windows_default_shell_probe_command(),
            SHELL_PROBE_TIMEOUT,
            16 * 1024,
        )
        .await
    {
        if !result.timed_out && !result.cancelled {
            if let Some(kind) = parse_windows_default_shell_output(&result.stdout) {
                return kind;
            }
        }
    }

    if let Ok(result) = connection
        .exec_capture(
            &build_windows_comspec_probe_command(),
            SHELL_PROBE_TIMEOUT,
            16 * 1024,
        )
        .await
    {
        if !result.timed_out && !result.cancelled {
            if let Some(kind) = parse_windows_comspec_probe_output(&result.stdout) {
                return kind;
            }
        }
    }

    InteractiveShell::Unknown
}

/// 目标终端此刻的状态（界面层采集后传给 [`check_can_send`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalTargetState {
    /// 找不到对应的终端（例如独立 SFTP 标签 / 文件窗口没有该主机的终端）。
    NoTerminal,
    /// 对应终端未连接或已断开。
    Disconnected,
    /// 终端已连上。
    Connected {
        /// 当前处于备用屏幕（vim / top / less / tmux 等全屏程序）。
        alt_screen: bool,
        /// 由 OSC 133 / 633 推断的命令运行状态：
        /// - `Some(true)`：确认有命令正在运行；
        /// - `Some(false)`：确认在提示符空闲；
        /// - `None`：远端无 shell 集成，无法判断（按规则允许发送）。
        command_running: Option<bool>,
    },
}

/// 拒绝往终端发送 `cd` 的原因（界面层据此映射为中英提示文案）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalCdRefusal {
    /// 找不到对应终端。
    NoTerminal,
    /// 终端未连接。
    Disconnected,
    /// 终端正在运行全屏程序（alt screen）。
    AltScreen,
    /// 终端里还有命令在运行（OSC 133 / 633）。
    CommandRunning,
    /// 目标路径为空。
    EmptyPath,
    /// 路径包含换行、回车、转义或其他控制字符。
    ControlChars,
    /// `cmd.exe` 目标路径包含双引号（无法安全放进 `"..."`）。
    CmdUnsupportedQuote,
    /// `cmd.exe` 目标路径包含 `%`（交互输入里双引号内的 `%VAR%` 仍会被展开为环境变量）。
    CmdUnsupportedPercent,
}

/// 判断目标终端此刻能否发送 `cd` 命令。
pub fn check_can_send(state: TerminalTargetState) -> Result<(), TerminalCdRefusal> {
    match state {
        TerminalTargetState::NoTerminal => Err(TerminalCdRefusal::NoTerminal),
        TerminalTargetState::Disconnected => Err(TerminalCdRefusal::Disconnected),
        TerminalTargetState::Connected {
            alt_screen: true, ..
        } => Err(TerminalCdRefusal::AltScreen),
        TerminalTargetState::Connected {
            alt_screen: false,
            command_running: Some(true),
        } => Err(TerminalCdRefusal::CommandRunning),
        TerminalTargetState::Connected {
            alt_screen: false,
            command_running: Some(false) | None,
        } => Ok(()),
    }
}

/// 规范化 Windows OpenSSH SFTP 返回的盘符路径（例如 `/C:/Users/foo` → `C:\Users\foo`）。
///
/// - 匹配 `/<盘符>:`（整串或后跟 `/` / `\`）时去掉前导 `/` 并把 `/` 转为 `\`；
/// - 匹配 `<盘符>:` 时把 `/` 转为 `\`；仅 `<盘符>:` 补 `\`，避免 `cmd` 把 `cd /d "C:"` 当查询盘符当前目录；
/// - `force_backslash` 为 `true`（`cmd.exe`）时其余路径也把 `/` 转为 `\`；为 `false`（`PowerShell`）时
///   保留 Linux `pwsh` 下的 `/home/...` 路径不动。
fn normalize_windows_path(path: &str, force_backslash: bool) -> String {
    let bytes = path.as_bytes();
    let stripped_drive = if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || bytes[3] == b'/' || bytes[3] == b'\\')
    {
        Some(&path[1..])
    } else if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
    {
        Some(path)
    } else {
        None
    };

    if let Some(drive_path) = stripped_drive {
        let mut out = drive_path.replace('/', "\\");
        if out.len() == 2 {
            out.push('\\');
        }
        return out;
    }

    if force_backslash {
        path.replace('/', "\\")
    } else {
        path.to_owned()
    }
}

/// PowerShell 单引号字符串把 ASCII `'` 和四个弯单引号（U+2018 / U+2019 / U+201A / U+201B）
/// 都视为定界符；每个都必须成对重复（写成自己两次），防止目录名里的弯引号提前结束字符串导致注入。
fn is_powershell_single_quote(ch: char) -> bool {
    matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}')
}

fn escape_powershell_single_quoted(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        out.push(ch);
        if is_powershell_single_quote(ch) {
            out.push(ch);
        }
    }
    out
}

/// 生成要发给终端的完整 `cd` 字节串：清行前缀 + 按 shell 正确转义的 `cd` 命令 + 回车（`\r`）。
///
/// - **POSIX（bash / zsh / sh / dash / ash / ksh）与未知 shell**：
///   `Ctrl+K Ctrl+U` + `cd -- '<路径>'\r`，路径中的 `'` 转义为 `'\''`。
/// - **fish**：
///   `Ctrl+K Ctrl+U` + `cd -- '<路径>'\r`；fish 单引号内 `\` 是转义符，因此把 `\` 转成 `\\`、
///   `'` 转成 `\'`（若用 POSIX 的 `'\''`，以 `\` 结尾的路径会破坏引号闭合）。
/// - **PowerShell**：
///   Windows 远端发 `Esc`、非 Windows（Linux / macOS）`pwsh` 发 `Ctrl+K Ctrl+U` +
///   `Set-Location -LiteralPath '<路径>'\r`；ASCII `'` 及弯单引号（`‘` `’` `‚` `‛`）全部成对重复；
///   Windows 远端自动把 `/C:/...` 规范成 `C:\...`。
/// - **cmd**：
///   `Esc` + `cd /d "<路径>"\r`；自动规范盘符路径和反斜杠，路径里带 `"` 或 `%` 时拒绝。
pub fn build_cd_command(path: &str, shell: InteractiveShell) -> Result<String, TerminalCdRefusal> {
    if path.is_empty() {
        return Err(TerminalCdRefusal::EmptyPath);
    }
    if path.chars().any(char::is_control) {
        return Err(TerminalCdRefusal::ControlChars);
    }

    let prefix = clear_input_prefix(shell);
    match shell {
        InteractiveShell::Posix | InteractiveShell::Unknown => {
            let escaped = path.replace('\'', "'\\''");
            Ok(format!("{prefix}cd -- '{escaped}'\r"))
        }
        InteractiveShell::Fish => {
            let escaped = path.replace('\\', "\\\\").replace('\'', "\\'");
            Ok(format!("{prefix}cd -- '{escaped}'\r"))
        }
        InteractiveShell::PowerShell { windows } => {
            let normalized = if windows {
                normalize_windows_path(path, false)
            } else {
                path.to_owned()
            };
            let escaped = escape_powershell_single_quoted(&normalized);
            Ok(format!("{prefix}Set-Location -LiteralPath '{escaped}'\r"))
        }
        InteractiveShell::Cmd => {
            if path.contains('"') {
                return Err(TerminalCdRefusal::CmdUnsupportedQuote);
            }
            if path.contains('%') {
                return Err(TerminalCdRefusal::CmdUnsupportedPercent);
            }
            let normalized = normalize_windows_path(path, true);
            Ok(format!("{prefix}cd /d \"{normalized}\"\r"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_cd_escapes_spaces_quotes_chinese_dollar_backtick_and_leading_dash() {
        let cmd = build_cd_command("/srv/my dir/it's 中文 $HOME `id`", InteractiveShell::Posix);
        assert_eq!(
            cmd,
            Ok("\x0b\x15cd -- '/srv/my dir/it'\\''s 中文 $HOME `id`'\r".to_owned())
        );

        // 以 `-` 开头或含反斜杠的路径在 POSIX 单引号 + `--` 下原样传递。
        assert_eq!(
            build_cd_command("/tmp/-weird/a\\b", InteractiveShell::Posix),
            Ok("\x0b\x15cd -- '/tmp/-weird/a\\b'\r".to_owned())
        );
    }

    #[test]
    fn unknown_shell_falls_back_to_posix() {
        let posix = build_cd_command("/srv/a 'b' $X", InteractiveShell::Posix);
        let unknown = build_cd_command("/srv/a 'b' $X", InteractiveShell::Unknown);
        assert_eq!(unknown, posix);
    }

    #[test]
    fn fish_cd_escapes_backslashes_and_single_quotes() {
        // fish 单引号内 `\` 会转义后面的 `'` 或 `\`，不能沿用 POSIX 的 `'\''`。
        let cmd = build_cd_command("/tmp/my dir/it's 中文 $HOME `id`\\", InteractiveShell::Fish);
        assert_eq!(
            cmd,
            Ok("\x0b\x15cd -- '/tmp/my dir/it\\'s 中文 $HOME `id`\\\\'\r".to_owned())
        );
    }

    #[test]
    fn powershell_cd_uses_esc_literal_path_and_doubles_all_single_quotes() {
        let win_ps = InteractiveShell::PowerShell { windows: true };
        let unix_pwsh = InteractiveShell::PowerShell { windows: false };

        // Windows OpenSSH SFTP 路径 `/C:/...` 规范成 `C:\...`，单引号写成 `''`，前缀 Esc。
        let cmd = build_cd_command("/C:/Users/O'Brien/My Docs 中文/$env:PATH/[1]", win_ps);
        assert_eq!(
            cmd,
            Ok(
                "\x1bSet-Location -LiteralPath 'C:\\Users\\O''Brien\\My Docs 中文\\$env:PATH\\[1]'\r"
                    .to_owned()
            )
        );

        // 已是反斜杠的 Windows 路径和盘符根目录。
        assert_eq!(
            build_cd_command("D:\\Work Space", win_ps),
            Ok("\x1bSet-Location -LiteralPath 'D:\\Work Space'\r".to_owned())
        );
        assert_eq!(
            build_cd_command("/C:", win_ps),
            Ok("\x1bSet-Location -LiteralPath 'C:\\'\r".to_owned())
        );

        // 非 Windows（Linux / macOS）上的 pwsh：发 Ctrl+K Ctrl+U（避免 Esc 被 Emacs 模式当 Meta 前缀）且保留正斜杠。
        assert_eq!(
            build_cd_command("/home/alice/my dir", unix_pwsh),
            Ok("\x0b\x15Set-Location -LiteralPath '/home/alice/my dir'\r".to_owned())
        );
    }

    /// 模拟 PowerShell 单引号词法器：把 ASCII `'` 与四个弯单引号都当作定界符，连续两个同种或任意
    /// 单引号定界符视为转义字面量；返回从首引号开始闭合后的剩余尾部字符串。
    fn parse_ps_single_quoted_literal(input: &str) -> Option<(String, &str)> {
        let mut chars = input.char_indices();
        let (_, open) = chars.next()?;
        if !is_powershell_single_quote(open) {
            return None;
        }
        let mut literal = String::new();
        let mut iter = chars.peekable();
        while let Some((idx, ch)) = iter.next() {
            if is_powershell_single_quote(ch) {
                if let Some(&(_, next_ch)) = iter.peek() {
                    if is_powershell_single_quote(next_ch) {
                        // 成对重复：字面量，字符串继续。
                        iter.next();
                        literal.push(ch);
                        continue;
                    }
                }
                // 单个定界符：字符串在此闭合。
                let rest = &input[idx + ch.len_utf8()..];
                return Some((literal, rest));
            }
            literal.push(ch);
        }
        None
    }

    #[test]
    fn powershell_cd_doubles_curly_single_quotes_and_prevents_injection() {
        let win_ps = InteractiveShell::PowerShell { windows: true };
        // 含 U+2018 ‘、U+2019 ’、U+201A ‚、U+201B ‛ 的路径全部成对重复。
        let curly_path = "/C:/Users/Bob\u{2019}s \u{2018}files\u{201A}\u{201B}";
        let cmd = build_cd_command(curly_path, win_ps).expect("valid path");
        assert_eq!(
            cmd,
            "\x1bSet-Location -LiteralPath 'C:\\Users\\Bob\u{2019}\u{2019}s \u{2018}\u{2018}files\u{201A}\u{201A}\u{201B}\u{201B}'\r"
        );

        // 构造注入样例：用弯单引号试图提前闭合字符串并拼接 `; calc.exe; #`。
        let evil = "/C:/Users/Bob\u{2019}; calc.exe; #";
        let evil_cmd = build_cd_command(evil, win_ps).expect("escaped safely");
        let after_flag = evil_cmd
            .strip_prefix("\x1bSet-Location -LiteralPath ")
            .expect("prefix");
        let (decoded, rest) =
            parse_ps_single_quoted_literal(after_flag).expect("properly closed literal");
        assert_eq!(
            decoded, "C:\\Users\\Bob\u{2019}; calc.exe; #",
            "注入片段必须完整留在单引号字面量内部"
        );
        assert_eq!(rest, "\r", "闭合引号之后只能紧跟回车，绝不能漏出注入命令");

        // 非 Windows pwsh 同样转义弯引号。
        let unix_evil = "/tmp/a\u{2018}; id; #";
        let unix_cmd = build_cd_command(unix_evil, InteractiveShell::PowerShell { windows: false })
            .expect("escaped");
        let unix_after = unix_cmd
            .strip_prefix("\x0b\x15Set-Location -LiteralPath ")
            .expect("unix pwsh prefix");
        let (unix_decoded, unix_rest) =
            parse_ps_single_quoted_literal(unix_after).expect("properly closed");
        assert_eq!(unix_decoded, unix_evil);
        assert_eq!(unix_rest, "\r");
    }

    #[test]
    fn cmd_cd_uses_esc_switches_drive_and_rejects_double_quotes_and_percent() {
        let cmd = build_cd_command("/C:/Program Files/中文 目录", InteractiveShell::Cmd);
        assert_eq!(
            cmd,
            Ok("\x1bcd /d \"C:\\Program Files\\中文 目录\"\r".to_owned())
        );

        assert_eq!(
            build_cd_command("D:\\My App", InteractiveShell::Cmd),
            Ok("\x1bcd /d \"D:\\My App\"\r".to_owned())
        );

        assert_eq!(
            build_cd_command("/C:", InteractiveShell::Cmd),
            Ok("\x1bcd /d \"C:\\\"\r".to_owned())
        );

        // 双引号会破坏 cmd 引号闭合，必须拒绝。
        assert_eq!(
            build_cd_command("C:\\bad\"path", InteractiveShell::Cmd),
            Err(TerminalCdRefusal::CmdUnsupportedQuote)
        );

        // `%` 在 cmd 交互输入的双引号内仍会展开环境变量（如 `%PATH%`），必须拒绝。
        assert_eq!(
            build_cd_command("/C:/Users/%PATH%/dir", InteractiveShell::Cmd),
            Err(TerminalCdRefusal::CmdUnsupportedPercent)
        );
        assert_eq!(
            build_cd_command("D:\\100%\\work", InteractiveShell::Cmd),
            Err(TerminalCdRefusal::CmdUnsupportedPercent)
        );
    }

    #[test]
    fn rejects_empty_and_control_characters_across_all_shells() {
        let shells = [
            InteractiveShell::Posix,
            InteractiveShell::Fish,
            InteractiveShell::PowerShell { windows: true },
            InteractiveShell::PowerShell { windows: false },
            InteractiveShell::Cmd,
            InteractiveShell::Unknown,
        ];
        for shell in shells {
            assert_eq!(
                build_cd_command("", shell),
                Err(TerminalCdRefusal::EmptyPath)
            );
            for bad in [
                "/tmp/a\nb",
                "/tmp/a\rb",
                "/tmp/a\0b",
                "/tmp/a\x1b[31mb",
                "/tmp/a\x07b",
                "/tmp/a\tb",
            ] {
                assert_eq!(
                    build_cd_command(bad, shell),
                    Err(TerminalCdRefusal::ControlChars),
                    "shell={shell:?}, bad={bad:?}"
                );
            }
        }
    }

    #[test]
    fn check_can_send_covers_alt_screen_running_unknown_idle_and_disconnected() {
        // 1. 备用屏幕（vim / top / less）：无论命令运行状态如何都拒绝。
        for running in [None, Some(false), Some(true)] {
            assert_eq!(
                check_can_send(TerminalTargetState::Connected {
                    alt_screen: true,
                    command_running: running,
                }),
                Err(TerminalCdRefusal::AltScreen)
            );
        }

        // 2. OSC 133 确认有命令正在运行：拒绝。
        assert_eq!(
            check_can_send(TerminalTargetState::Connected {
                alt_screen: false,
                command_running: Some(true),
            }),
            Err(TerminalCdRefusal::CommandRunning)
        );

        // 3. OSC 133 确认空闲，或无 shell 集成（未知）：允许发送。
        assert_eq!(
            check_can_send(TerminalTargetState::Connected {
                alt_screen: false,
                command_running: Some(false),
            }),
            Ok(())
        );
        assert_eq!(
            check_can_send(TerminalTargetState::Connected {
                alt_screen: false,
                command_running: None,
            }),
            Ok(())
        );

        // 4. 未连接 / 找不到对应终端：拒绝。
        assert_eq!(
            check_can_send(TerminalTargetState::Disconnected),
            Err(TerminalCdRefusal::Disconnected)
        );
        assert_eq!(
            check_can_send(TerminalTargetState::NoTerminal),
            Err(TerminalCdRefusal::NoTerminal)
        );
    }
}
