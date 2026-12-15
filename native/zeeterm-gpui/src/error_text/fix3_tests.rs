//! V2-I18N-FIX3 的英文整句测试：错误都从真实触发路径构造，断言英文界面下整句是英文、
//! 参数（路径、文件名、服务器原文）原样在，中文界面逐字等于核心的 `Display`。

use zeeterm_core::sftp::archive::{ArchiveError, CompressFormat, classify_compress};
use zeeterm_core::sftp::error::{SftpError, timeout_error};
use zeeterm_core::sftp::local::{check_child_name, ensure_inside};
use zeeterm_core::sftp::server_copy::{CpFailure, classify_cp_result};
use zeeterm_core::sftp::transfer::plan::plan_upload;

use super::{error_text_in, reason_text_in};
use crate::i18n::Lang;

fn has_han(text: &str) -> bool {
    text.chars()
        .any(|ch| (0x4E00..=0x9FFF).contains(&(ch as u32)))
}

/// 英文整句里不能有汉字（参数是数据，这里的参数都是 ASCII）。
fn assert_english(text: &str) {
    assert!(!has_han(text), "英文界面出现了中文：{text}");
}

#[test]
fn sftp_invalid_input_names_are_english_with_parameters() {
    // 保留名：核心给的是 `NameFix` 代码，英文界面重新生成说明。
    // 保留名只有 Windows 的名字规则才有；Linux 上 `CON` 是普通名字，改用 `a/b`（`/` 在哪里都不能进名字）。
    #[cfg(windows)]
    let (bad_name, reason) = ("CON", "reserved Windows name");
    #[cfg(not(windows))]
    let (bad_name, reason) = ("a/b", "illegal character / replaced with _");
    let err = check_child_name(bad_name).expect_err("这个名字不能直接用");
    let en = error_text_in(Lang::En, &err);
    assert_english(&en);
    assert!(
        en.contains(&format!("\"{bad_name}\" cannot be used as a file name")),
        "{en}"
    );
    assert!(en.contains(reason), "{en}");
    // 中文逐字等于核心的 Display。
    assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());

    let empty = check_child_name("  ").expect_err("空名字");
    assert_eq!(
        error_text_in(Lang::En, &empty),
        "Invalid input: The name cannot be empty"
    );

    let dots = check_child_name("..").expect_err("点点");
    assert_eq!(
        error_text_in(Lang::En, &dots),
        "Invalid input: The name cannot be . or .."
    );
}

#[test]
fn sftp_target_outside_keeps_both_paths() {
    let err = ensure_inside(
        std::path::Path::new("C:/zeeterm-dev-data/dl"),
        std::path::Path::new("C:/zeeterm-dev-data/other/a.txt"),
    )
    .expect_err("目标在所选目录外");
    let en = error_text_in(Lang::En, &err);
    assert_english(&en);
    assert!(en.starts_with("Invalid input: Target path "), "{en}");
    assert!(en.contains("other"), "{en}");
    assert!(en.contains("dl"), "{en}");
    assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());
}

#[test]
fn sftp_remote_timeout_is_a_full_english_sentence() {
    let err = timeout_error(30);
    assert_eq!(
        error_text_in(Lang::En, &err),
        "Remote error: The server did not respond for 30 seconds (SFTP request timed out)"
    );
    assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());
}

#[test]
fn archive_failures_are_english_and_nest_the_cause() {
    let missing = classify_compress(CompressFormat::Zip, Some(127), "").expect_err("没有 zip");
    let err = ArchiveError::Failed(missing);
    let en = error_text_in(Lang::En, &err);
    assert_eq!(en, "The zip command was not found on the server");
    assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());

    // 退出码和服务器 stderr 原文作为参数保留。
    let failed = classify_compress(CompressFormat::TarGz, Some(2), "tar: boom: No space left")
        .expect_err("tar 失败");
    let en = error_text_in(Lang::En, &ArchiveError::Failed(failed));
    assert_eq!(
        en,
        "Compression failed (exit code 2): tar: boom: No space left"
    );

    // 内层的 SFTP 错误也按当前语言生成。
    let wrapped = ArchiveError::from(SftpError::PermissionDenied {
        path: "/srv/a".into(),
    });
    let en = error_text_in(Lang::En, &wrapped);
    assert_eq!(en, "Permission denied: /srv/a");
    assert_eq!(error_text_in(Lang::Zh, &wrapped), wrapped.to_string());
    assert_eq!(
        error_text_in(Lang::En, &ArchiveError::UnsafeEntries),
        "The archive contains paths that point outside the target directory; extraction was refused"
    );
}

#[test]
fn server_side_copy_failures_are_english() {
    let failure =
        classify_cp_result(Some(1), " cp: cannot stat 'x' ", false).expect_err("cp 退出码 1");
    assert!(matches!(failure, CpFailure::Failed(_)));
    let en = error_text_in(Lang::En, &failure);
    assert_eq!(
        en,
        "cp on the server failed (exit code 1): cp: cannot stat 'x'"
    );
    assert_eq!(error_text_in(Lang::Zh, &failure), failure.to_string());

    let not_found = classify_cp_result(Some(127), "", false).expect_err("没有 cp");
    let CpFailure::NotAvailable(reason) = &not_found else {
        panic!("127 应该是用不了");
    };
    assert_eq!(
        reason_text_in(Lang::En, reason),
        "The cp command was not found on the server"
    );
}

#[test]
fn transfer_plan_notes_are_english_sentences() {
    // 一个带空子目录的本地目录：上传计划里有「空目录」和「共 N 个文件」两条说明。
    let _root_guard = tempfile::Builder::new()
        .prefix("zeeterm-fix3-plan-")
        .tempdir()
        .expect("建临时目录");
    let root = _root_guard.path().to_path_buf();
    std::fs::create_dir_all(root.join("empty-dir")).expect("建临时目录");
    std::fs::write(root.join("a.txt"), b"x").expect("写临时文件");
    let plan = plan_upload(&root, "/srv/up", true).expect("展开上传计划");

    let notes: Vec<String> = plan
        .notes
        .iter()
        .map(|note| reason_text_in(Lang::En, note))
        .collect();
    assert!(
        notes.contains(&"Empty directory empty-dir will be created too".to_owned()),
        "{notes:?}"
    );
    assert!(notes.contains(&"1 files in total".to_owned()), "{notes:?}");
    for note in &notes {
        assert_english(note);
    }
    // 中文逐字等于核心的原文。
    for note in &plan.notes {
        assert_eq!(reason_text_in(Lang::Zh, note), note.zh());
    }
}

#[test]
fn sync_package_errors_are_english_with_parameters() {
    use zeeterm_core::sync::crypto::open;
    use zeeterm_core::sync::error::SyncError;

    // 不是加密包：serde 的原文作为参数保留，前缀按类型出词。
    let err = open(b"{}", "pw").expect_err("空对象不是加密包");
    let en = error_text_in(Lang::En, &err);
    assert!(
        en.starts_with("Invalid sync package: Not a valid encrypted package: "),
        "{en}"
    );
    assert_english(&en);
    assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());

    // 限流：等待时间按语言进位出词，中文逐字等于核心的 Display。
    let limited = SyncError::RateLimited {
        service: "GitHub".into(),
        retry_after_secs: 90,
    };
    assert_eq!(
        error_text_in(Lang::En, &limited),
        "GitHub is rate limiting requests; retry in about 2 minutes"
    );
    assert_eq!(error_text_in(Lang::Zh, &limited), limited.to_string());

    assert_eq!(
        error_text_in(Lang::En, &SyncError::WrongPassword),
        "Wrong master password (or the file header was modified)"
    );
}

#[test]
fn storage_backend_errors_are_english_and_nested() {
    use zeeterm_core::sync::error::SyncError;
    use zeeterm_core::sync::github::{GithubApi, GithubConfig};
    use zeeterm_core::sync::webdav::{WebDavConfig, WebDavRaw};

    // GitHub：没填令牌（表单校验），经 SyncError 包一层之后仍是整句英文。
    let storage = GithubApi::new(
        &GithubConfig {
            api_base: String::new(),
            token: String::new(),
            gist_id: String::new(),
            allow_insecure_http: false,
        },
        None,
        false,
    )
    .err()
    .expect("没有令牌不能创建");
    let en = error_text_in(Lang::En, &storage);
    assert_eq!(en, "Storage read/write failed: Enter a GitHub token");
    assert_eq!(error_text_in(Lang::Zh, &storage), storage.to_string());
    let wrapped = SyncError::from(storage);
    assert_eq!(
        error_text_in(Lang::En, &wrapped),
        "Storage error: Storage read/write failed: Enter a GitHub token"
    );
    assert_eq!(error_text_in(Lang::Zh, &wrapped), wrapped.to_string());

    // WebDAV：地址协议不对，协议名作为参数保留。
    let config = WebDavConfig {
        url: "ftp://dav.example.com/".into(),
        directory: String::new(),
        username: "u".into(),
        password: "p".into(),
        allow_insecure_http: false,
    };
    let err = WebDavRaw::new(&config, None).err().expect("ftp 不支持");
    let en = error_text_in(Lang::En, &err);
    assert_eq!(
        en,
        "Storage read/write failed: The WebDAV address only supports http(s), got ftp://"
    );
    assert_english(&en);
}

#[test]
fn host_key_change_names_the_record_and_the_advice_in_english() {
    use std::path::PathBuf;
    use zeeterm_core::error::{HostKeyMismatch, ZeetermError};
    use zeeterm_core::ssh::known_hosts::StoredIn;

    let build = |stored_in: StoredIn| {
        ZeetermError::HostKeyChanged(Box::new(HostKeyMismatch {
            host: "web-1".into(),
            port: 22,
            key_type: "ssh-ed25519".into(),
            stored: "SHA256:old".into(),
            presented: "SHA256:new".into(),
            stored_in: stored_in.describe(),
            advice: stored_in.advice("web-1", 22),
            source: stored_in.source("web-1", 22),
        }))
    };

    // 旧记录在只读的系统文件里：英文给出文件路径和用户自己执行的命令。
    let system = build(StoredIn::System(PathBuf::from("/etc/ssh/ssh_known_hosts")));
    let en = error_text_in(Lang::En, &system);
    assert_english(&en);
    assert!(
        en.contains("(recorded in the system file /etc/ssh/ssh_known_hosts (read-only for us))"),
        "{en}"
    );
    assert!(en.contains("ssh-keygen -R \"web-1\""), "{en}");
    assert!(en.contains("Saved: SHA256:old"), "{en}");
    assert_eq!(error_text_in(Lang::Zh, &system), system.to_string());

    // 旧记录在自己的 known_hosts 里：英文指向主机的「Advanced」设置。
    let own = build(StoredIn::Our);
    let en = error_text_in(Lang::En, &own);
    assert_english(&en);
    assert!(en.contains("recorded in ZeeTerm's own known_hosts"), "{en}");
    assert!(en.contains("Clear Saved Fingerprint"), "{en}");
    assert_eq!(error_text_in(Lang::Zh, &own), own.to_string());
}

#[test]
fn ssh_agent_failures_carry_the_concrete_reason_in_english() {
    use zeeterm_core::error::{AuthCauses, Reason, ZeetermError, reason_keys};

    let err = ZeetermError::AllAuthFailed {
        tried: "ssh-agent（x）、密码".into(),
        remaining: "publickey".into(),
        tried_codes: "agent_error\u{1f}password".into(),
        remaining_codes: "publickey".into(),
        causes: Some(Box::new(AuthCauses {
            agent: Some(ZeetermError::AgentUnavailable(Reason::new(
                reason_keys::AGENT_PIPE_UNREACHABLE,
                "没连上 OpenSSH agent 的命名管道，也没连上 Pageant",
            ))),
            key: None,
        })),
    };
    let en = error_text_in(Lang::En, &err);
    assert_english(&en);
    assert!(
        en.contains("tried these methods: ssh-agent (ssh-agent is unavailable: "),
        "{en}"
    );
    assert!(en.contains("OpenSSH agent"), "{en}");
    assert!(en.contains("password"), "{en}");
}

#[test]
fn private_key_exchange_failures_carry_the_concrete_reason_in_english() {
    use zeeterm_core::error::{AuthCauses, ZeetermError};

    let err = ZeetermError::AllAuthFailed {
        tried: "私钥（id_ed25519，认证过程出错：x）、密码".into(),
        remaining: "password".into(),
        tried_codes: "key_error:id_ed25519\u{1f}password".into(),
        remaining_codes: "password".into(),
        causes: Some(Box::new(AuthCauses {
            agent: None,
            key: Some(ZeetermError::Ssh(russh::Error::RequestDenied)),
        })),
    };
    let en = error_text_in(Lang::En, &err);
    assert_english(&en);
    assert!(
        en.contains("tried these methods: private key (id_ed25519: "),
        "{en}"
    );
    assert!(en.contains("rejected by the other party"), "{en}");
    assert!(en.contains("password"), "{en}");
    // 中文界面照旧用核心给的整句，里面带着过程出错的原因
    assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());
}

#[test]
fn x11_failures_are_english_in_errors_and_in_the_terminal_notice() {
    use zeeterm_core::error::{Reason, ZeetermError, reason_keys};
    use zeeterm_core::x11::X11Failure;

    // ServerNoReply 的 detail 是带 key 的原因（发送请求失败），整句英文，系统错误原文照留。
    let failure = X11Failure::ServerNoReply {
        detail: Reason::new(reason_keys::X11_SEND_FAILED, "发送请求失败：channel closed")
            .with("cause", "channel closed"),
    };
    let err = ZeetermError::X11(failure.clone());
    let en = error_text_in(Lang::En, &err);
    assert_eq!(
        en,
        "Could not start X11 forwarding: The server did not reply to the X11 forwarding request: Failed to send the request: channel closed"
    );
    assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());

    let line = super::x11_advice_en(&X11Failure::NoLocalXServer {
        display: "127.0.0.1:6020".into(),
        installable: true,
    });
    assert_english(&line);
    assert!(
        line.contains("connecting to 127.0.0.1:6020 failed"),
        "{line}"
    );
    assert!(line.contains("install VcXsrv in one click"), "{line}");
    // 没有 VcXsrv 可装（installable 为假）时：Linux 提示检查桌面会话的 X 服务器，Windows 提示换别的 X 服务器。
    let line = super::x11_advice_en(&X11Failure::NoLocalXServer {
        display: ":0".into(),
        installable: false,
    });
    if cfg!(unix) {
        assert!(
            !line.contains("VcXsrv") && line.contains("Xwayland"),
            "{line}"
        );
    } else {
        assert!(line.contains("X410"), "{line}");
    }
    let line = super::x11_advice_en(&X11Failure::NoXDisplay);
    assert_english(&line);
    assert!(line.contains("Xwayland") && line.contains("Xorg"), "{line}");
    assert!(!line.contains("VcXsrv"), "{line}");
    let line = super::x11_advice_en(&failure);
    assert!(
        line.contains("Failed to send the request: channel closed"),
        "{line}"
    );
    assert_english(&line);
}

#[test]
fn connection_test_results_are_english_sentences() {
    use zeeterm_core::error::ZeetermError;
    use zeeterm_core::ssh::connection_test::{
        FailurePhase, HopRole, Interaction, TestStage, classify_failure, identity_pending_headline,
        login_interactive_headline, ssh_success_headline,
    };

    let refused = ZeetermError::Connect {
        host: "web-1".into(),
        port: 22,
        tried: "web-1:22".into(),
        source: std::io::Error::from(std::io::ErrorKind::ConnectionRefused),
    };
    let failure = classify_failure(
        &refused,
        FailurePhase::Connect { via_proxy: false },
        HopRole::Target,
        "",
        Interaction::default(),
    );
    assert_eq!(failure.stage, TestStage::Connect);
    assert_eq!(
        reason_text_in(Lang::En, &failure.message),
        "Connection refused: nothing is listening on web-1:22, or a firewall rejected it"
    );
    assert_eq!(
        reason_text_in(Lang::Zh, &failure.message),
        failure.message.zh()
    );

    // 跳板机那一跳：标签 + 内层原因都按语言出。
    let jump = classify_failure(
        &ZeetermError::AuthFailed,
        FailurePhase::Handshake,
        HopRole::Jump,
        "Jump host edge-1",
        Interaction::default(),
    );
    assert_eq!(jump.stage, TestStage::Jump);
    assert_eq!(
        reason_text_in(Lang::En, &jump.message),
        "Jump host edge-1: Authentication failed: wrong user name or password"
    );

    assert_eq!(
        reason_text_in(
            Lang::En,
            &ssh_success_headline(86, Some("SSH-2.0-OpenSSH_9.6"))
        ),
        "Connection and login verified in 86 ms, server SSH-2.0-OpenSSH_9.6"
    );

    // 部分完成的结果：英文整句，且不说成失败 / 密码错误；中文界面逐字等于核心库的中文原文。
    let first = identity_pending_headline(false, None);
    assert_eq!(
        reason_text_in(Lang::En, &first),
        "Network and SSH response check passed; the login will be verified on the first normal connection"
    );
    assert_eq!(reason_text_in(Lang::Zh, &first), first.zh());
    let other = identity_pending_headline(true, None);
    let en = reason_text_in(Lang::En, &other);
    assert_english(&en);
    assert!(en.contains("key type") && en.contains("different"), "{en}");
    assert!(!en.contains("first normal connection"), "{en}");
    let jump = identity_pending_headline(false, Some("Jump host edge-1"));
    let en = reason_text_in(Lang::En, &jump);
    assert_english(&en);
    assert!(
        en.starts_with("Jump host edge-1: reachable, later hops were not tested"),
        "{en}"
    );
    let jump_other = identity_pending_headline(true, Some("Jump host edge-1"));
    let en = reason_text_in(Lang::En, &jump_other);
    assert_english(&en);
    assert!(en.contains("later hops were not tested"), "{en}");
    let interactive = login_interactive_headline(None);
    let en = reason_text_in(Lang::En, &interactive);
    assert_english(&en);
    assert!(en.contains("interactive verification"), "{en}");
    assert!(
        !en.contains("wrong") && !en.contains("failed"),
        "不能说成密码错误 / 失败：{en}"
    );
    let interactive_jump = login_interactive_headline(Some("Jump host edge-1"));
    let en = reason_text_in(Lang::En, &interactive_jump);
    assert_english(&en);
    assert!(
        en.starts_with("Jump host edge-1:") && en.contains("later hops were not tested"),
        "{en}"
    );
}

#[test]
fn agent_errors_read_as_full_sentences_in_chinese_and_english() {
    use zeeterm_core::ai::agent::AgentError;
    use zeeterm_core::ai::agent::codex::startup::{plan_disabled_features, startup_refusal_reason};
    use zeeterm_core::ai::agent::process::{attach_tails, push_tail, tail_buf, tail_parts};
    use zeeterm_core::error::{Reason, reason_keys};

    // 1. 启动超时（带 stdout 尾部，对应 issue #37）
    let stdout = tail_buf();
    push_tail(&stdout, "server listening on http://127.0.0.1:36195", 20);
    let tails = tail_parts(&stdout, &tail_buf());
    let timeout = AgentError::StartFailed(attach_tails(
        Reason::new(reason_keys::AGENT_READY_TIMEOUT, "等待就绪超时（60 秒）")
            .with("agent", "opencode")
            .with("secs", 60),
        &tails,
    ));
    let timeout_en = error_text_in(Lang::En, &timeout);
    assert_english(&timeout_en);
    assert_eq!(
        timeout_en,
        "Failed to start the agent: opencode did not report ready within 60 seconds. Last output: server listening on http://127.0.0.1:36195"
    );
    assert_eq!(error_text_in(Lang::Zh, &timeout), timeout.to_string());
    assert_eq!(
        error_text_in(Lang::Zh, &timeout),
        "智能体启动失败：等待就绪超时（60 秒），stdout 尾部：server listening on http://127.0.0.1:36195"
    );

    // 1b. 启动失败同时带 stdout 和 stderr 尾部
    let stderr = tail_buf();
    push_tail(&stderr, "EADDRINUSE", 20);
    let both_tails = tail_parts(&stdout, &stderr);
    let early = AgentError::StartFailed(attach_tails(
        Reason::new(reason_keys::AGENT_EXITED_EARLY, "进程提前退出").with("agent", "opencode"),
        &both_tails,
    ));
    let early_en = error_text_in(Lang::En, &early);
    assert_english(&early_en);
    assert!(
        early_en.contains("opencode exited before reporting ready")
            && early_en.contains("Last stdout: server listening on http://127.0.0.1:36195")
            && early_en.contains("Last stderr: EADDRINUSE"),
        "{early_en}"
    );
    assert_eq!(error_text_in(Lang::Zh, &early), early.to_string());

    // 2. 找不到智能体
    let missing = AgentError::NotFound(
        Reason::new(reason_keys::AGENT_BINARY_NOT_FOUND, "未找到 opencode")
            .with("agent", "opencode"),
    );
    let missing_en = error_text_in(Lang::En, &missing);
    assert_english(&missing_en);
    assert_eq!(missing_en, "Agent not found: could not find opencode");
    assert_eq!(error_text_in(Lang::Zh, &missing), missing.to_string());

    // 3. HTTP 错误
    let http_send = AgentError::Transport(
        Reason::new(
            reason_keys::AGENT_SEND_HTTP,
            "发送失败：HTTP 502 Bad Gateway",
        )
        .with("status", "502 Bad Gateway"),
    );
    let http_send_en = error_text_in(Lang::En, &http_send);
    assert_english(&http_send_en);
    assert_eq!(
        http_send_en,
        "Agent communication error: failed to send message: HTTP 502 Bad Gateway"
    );
    assert_eq!(error_text_in(Lang::Zh, &http_send), http_send.to_string());

    let http_models = AgentError::Transport(
        Reason::new(
            reason_keys::AGENT_MODELS_HTTP,
            "取模型列表失败：HTTP 500 Internal Server Error",
        )
        .with("status", "500 Internal Server Error"),
    );
    let http_models_en = error_text_in(Lang::En, &http_models);
    assert_english(&http_models_en);
    assert_eq!(
        http_models_en,
        "Agent communication error: failed to load model list: HTTP 500 Internal Server Error"
    );
    assert_eq!(
        error_text_in(Lang::Zh, &http_models),
        http_models.to_string()
    );

    // 4. Codex 嵌套启动拒绝（内层原因也生成英文）
    let inner = plan_disabled_features(&[]).expect_err("empty feature list");
    let refusal = AgentError::StartFailed(startup_refusal_reason(inner));
    let refusal_en = error_text_in(Lang::En, &refusal);
    assert_english(&refusal_en);
    assert_eq!(
        refusal_en,
        "Failed to start the agent: could not confirm that Codex's local tools are disabled, so startup was stopped: `codex features list` failed or returned empty output"
    );
    assert_eq!(error_text_in(Lang::Zh, &refusal), refusal.to_string());

    // 5. Busy 与 Other（含中文路径参数时仅保留数据原文，其余无中文）
    assert_eq!(
        error_text_in(Lang::En, &AgentError::Busy),
        "The previous turn has not finished yet"
    );
    assert_eq!(
        error_text_in(Lang::Zh, &AgentError::Busy),
        AgentError::Busy.to_string()
    );

    let bad_model = AgentError::Other(
        Reason::new(
            reason_keys::AGENT_INVALID_MODEL_ID,
            "模型 id 格式不对：bad-model（要 provider/model）",
        )
        .with("model", "bad-model"),
    );
    assert_eq!(
        error_text_in(Lang::En, &bad_model),
        "invalid model id format: bad-model (expected provider/model)"
    );
    assert_eq!(error_text_in(Lang::Zh, &bad_model), bad_model.to_string());

    let cn_path = r"C:\zeeterm-dev-data\配置\config.toml";
    let cfg_err = AgentError::StartFailed(startup_refusal_reason(
        Reason::new(
            reason_keys::AGENT_CODEX_CONFIG_UNREADABLE,
            format!(
                "读不了 {cn_path}：没法确认用户配了哪些 MCP 服务，所以不启动 codex（R-2 第 3 节）"
            ),
        )
        .with("path", cn_path),
    ));
    let cfg_en = error_text_in(Lang::En, &cfg_err);
    assert!(cfg_en.contains(cn_path), "{cfg_en}");
    assert_english(&cfg_en.replace(cn_path, ""));
    assert_eq!(error_text_in(Lang::Zh, &cfg_err), cfg_err.to_string());
}
