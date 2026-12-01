//! 主机 CSV 解析、计划、落库、导出与往返一致性测试。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::*;
use crate::model::{
    AuthMethod, GroupDraft, Host, HostDraft, Identity, IdentityDraft, IdentityKind, Protocol,
    ProtocolSettings, Proxy, ProxyDraft, ProxyKind, ProxyMode,
};
use crate::ssh::auth::KeySource;
use crate::store::Database;

fn ctx<'a>(
    hosts: &'a [Host],
    identities: &'a [Identity],
    proxies: &'a [Proxy],
) -> CsvImportContext<'a> {
    CsvImportContext {
        hosts,
        identities,
        proxies,
        home: None,
    }
}

fn sample_host(id: i64, name: &str, protocol: Protocol, host: &str, port: u16, user: &str) -> Host {
    Host {
        id,
        group_id: None,
        name: name.to_owned(),
        host: host.to_owned(),
        port,
        username: user.to_owned(),
        auth_method: AuthMethod::Password,
        identity_id: None,
        proxy_id: None,
        jump_host_id: None,
        proxy_mode: ProxyMode::Default,
        tags: Vec::new(),
        sort: 0,
        legacy_algorithms: false,
        protocol: ProtocolSettings::new(protocol),
        created_at: 0,
        updated_at: 0,
    }
}

fn sample_key_identity(id: i64, name: &str, path: &str) -> Identity {
    Identity {
        id,
        name: name.to_owned(),
        kind: IdentityKind::KeyFile,
        key_path: Some(path.to_owned()),
        has_secret: true,
    }
}

fn sample_proxy(id: i64, name: &str) -> Proxy {
    Proxy {
        id,
        name: name.to_owned(),
        kind: ProxyKind::Socks5,
        host: "192.0.2.200".to_owned(),
        port: 1080,
        username: None,
        has_secret: false,
    }
}

// ---------- CSV 解析 ----------

#[test]
fn parses_rfc4180_quotes_escaped_quotes_embedded_newlines_and_crlf_lf() {
    let input = concat!(
        "Label,Hostname,Username,Tags\r\n",
        "\"web, \"\"prod\"\"\",192.0.2.1,root,\"a;b\"\r\n",
        "\"line1\nline2\",192.0.2.2,admin,tag1\n",
    );
    let parsed = parse_csv(input).expect("应能解析");
    assert_eq!(parsed.delimiter, CsvDelimiter::Comma);
    assert_eq!(parsed.rows.len(), 2);
    assert_eq!(parsed.rows[0].label, "web, \"prod\"");
    assert_eq!(parsed.rows[0].hostname, "192.0.2.1");
    assert_eq!(parsed.rows[0].line, 2);
    assert_eq!(parsed.rows[1].label, "line1\nline2");
    assert_eq!(parsed.rows[1].line, 3);
}

#[test]
fn detects_tab_and_comma_delimiters_from_unquoted_header() {
    let tsv = "Label\tHostname\tUsername\tNotes\nweb\t192.0.2.1\troot\tignored\n";
    let parsed = parse_csv(tsv).expect("Tab 分隔应能解析");
    assert_eq!(parsed.delimiter, CsvDelimiter::Tab);
    assert_eq!(parsed.unknown_columns, ["Notes"]);
    assert_eq!(parsed.rows.len(), 1);
    assert_eq!(parsed.rows[0].label, "web");
    assert_eq!(parsed.rows[0].hostname, "192.0.2.1");

    // 引号里的 Tab 不触发 Tab 识别，仍然按逗号切分。
    let quoted_tab = "\"Label\tX\",Hostname,Label,Username\nignore,192.0.2.1,web,root\n";
    let parsed = parse_csv(quoted_tab).expect("引号内 Tab 不算分隔符");
    assert_eq!(parsed.delimiter, CsvDelimiter::Comma);
    assert_eq!(parsed.rows[0].label, "web");
}

#[test]
fn skips_empty_lines_strips_bom_and_handles_case_insensitive_reordered_headers() {
    let input = "\u{feff}\r\n\n  hostname , LABEL , username , Notes , LocalShell \r\n\r\n  192.0.2.5 , app , deploy , n1 , bash \n   \n";
    let parsed = parse_csv(input).expect("带 BOM 和空行应能解析");
    assert_eq!(parsed.unknown_columns, ["Notes", "LocalShell"]);
    assert_eq!(parsed.rows.len(), 1);
    assert_eq!(parsed.rows[0].label.trim(), "app");
    assert_eq!(parsed.rows[0].hostname.trim(), "192.0.2.5");
    assert_eq!(parsed.rows[0].username.trim(), "deploy");
}

#[test]
fn rejects_oversized_files_and_too_many_rows_and_unclosed_quotes() {
    let huge = "a".repeat(MAX_CSV_BYTES + 1);
    assert_eq!(
        parse_csv(&huge),
        Err(CsvParseError::TooLarge {
            max_bytes: MAX_CSV_BYTES
        })
    );

    let mut too_many = String::from("Label,Hostname,Username\n");
    for i in 0..=MAX_CSV_ROWS {
        too_many.push_str(&format!("h{i},192.0.2.1,root\n"));
    }
    assert_eq!(
        parse_csv(&too_many),
        Err(CsvParseError::TooManyRows {
            max_rows: MAX_CSV_ROWS
        })
    );

    assert_eq!(parse_csv("   \r\n\n"), Err(CsvParseError::Empty));
    assert_eq!(
        parse_csv("Label,Hostname\n\"unclosed,192.0.2.1\n"),
        Err(CsvParseError::UnclosedQuote { line: 2 })
    );
}

// ---------- 计划与校验 ----------

#[test]
fn validates_required_fields_port_protocol_auth_and_legacy_algorithms() {
    let csv = concat!(
        "Label,Protocol,Hostname,Port,Username,Auth,KeyPath,LegacyAlgorithms\n",
        ",ssh,192.0.2.1,22,root,password,,false\n",
        "bad-proto,serial,192.0.2.1,22,root,password,,false\n",
        "bad-port,ssh,192.0.2.1,70000,root,password,,false\n",
        "zero-port,ssh,192.0.2.1,0,root,password,,false\n",
        "no-user,ssh,192.0.2.1,22,,password,,false\n",
        "bad-host,ssh,bad host *,22,root,password,,false\n",
        "no-key,ssh,192.0.2.1,22,root,key,,false\n",
        "telnet-key,telnet,192.0.2.1,,admin,key,/k,false\n",
        "bad-legacy,ssh,192.0.2.1,22,root,password,,maybe\n",
        "telnet-ok,telnet,192.0.2.10,,,password,,\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let rows = build_rows(&parsed, &ctx(&[], &[], &[]));
    assert_eq!(rows.len(), 10);

    assert!(rows[0].errors.contains(&CsvRowError::MissingLabel));
    assert!(rows[1]
        .errors
        .contains(&CsvRowError::UnsupportedProtocol("serial".into())));
    assert!(rows[2]
        .errors
        .contains(&CsvRowError::InvalidPort("70000".into())));
    assert!(rows[3]
        .errors
        .contains(&CsvRowError::InvalidPort("0".into())));
    assert!(rows[4].errors.contains(&CsvRowError::MissingUsername));
    assert!(rows[5]
        .errors
        .iter()
        .any(|err| matches!(err, CsvRowError::InvalidHostname(_))));
    assert!(rows[6].errors.contains(&CsvRowError::MissingKeyPath));
    assert!(rows[7].errors.contains(&CsvRowError::TelnetPasswordOnly));
    assert!(rows[8]
        .errors
        .contains(&CsvRowError::InvalidLegacyAlgorithms("maybe".into())));

    // Telnet 端口空 = 23，用户名可空。
    assert!(rows[9].is_valid());
    assert_eq!(rows[9].protocol, Protocol::Telnet);
    assert_eq!(rows[9].port, 23);
    assert_eq!(rows[9].username, "");

    // 有错的行默认不勾；即便强行传入 true，计划里也会过滤掉。
    let selected = default_selection(&rows);
    assert_eq!(
        selected,
        vec![false, false, false, false, false, false, false, false, false, true]
    );
    let plan = plan_import(&rows, &vec![true; rows.len()], &ctx(&[], &[], &[]));
    assert_eq!(plan.order, vec![9]);
}

#[test]
fn detects_existing_hosts_with_ipv6_normalization_and_defaults_them_unchecked() {
    let existing = vec![
        sample_host(1, "old-v6", Protocol::Ssh, "2001:db8::1", 22, "root"),
        sample_host(2, "old-tel", Protocol::Telnet, "192.0.2.9", 23, ""),
    ];
    let csv = concat!(
        "Label,Protocol,Hostname,Port,Username\n",
        "dup-v6,ssh,[2001:DB8::1],,root\n",
        "dup-tel,telnet,192.0.2.9,,\n",
        "fresh,ssh,192.0.2.88,2222,ops\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let rows = build_rows(&parsed, &ctx(&existing, &[], &[]));
    assert_eq!(rows[0].address, "2001:DB8::1");
    assert!(rows[0].exists);
    assert!(rows[1].exists);
    assert!(!rows[2].exists);
    assert_eq!(default_selection(&rows), vec![false, false, true]);
}

#[test]
fn splits_group_paths_infers_auth_and_deduplicates_tags() {
    let csv = concat!(
        "Label,Group,Hostname,Username,Auth,KeyPath,Tags,LegacyAlgorithms\n",
        "k1, 生产 / / 香港 ,192.0.2.1,root,,~/.ssh/id_ed25519, web ; prod ; ; web ,yes\n",
        "p1,,192.0.2.2,root,,,,1\n",
        "a1,测试,192.0.2.3,root,agent,,,0\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let rows = build_rows(&parsed, &ctx(&[], &[], &[]));
    assert_eq!(rows[0].group_path, vec!["生产", "香港"]);
    assert_eq!(rows[0].auth_method, AuthMethod::Key);
    assert_eq!(rows[0].tags, vec!["web", "prod"]);
    assert!(rows[0].legacy_algorithms);

    assert!(rows[1].group_path.is_empty());
    assert_eq!(rows[1].auth_method, AuthMethod::Password);
    assert!(rows[1].legacy_algorithms);

    assert_eq!(rows[2].auth_method, AuthMethod::Agent);
    assert!(!rows[2].legacy_algorithms);
}

#[test]
fn expands_tilde_in_key_path_with_home_and_keeps_others() {
    let csv = concat!(
        "Label,Hostname,Username,KeyPath\n",
        "slash,192.0.2.1,root,~/.ssh/id_ed25519\n",
        "backslash,192.0.2.2,root,~\\.ssh\\id_rsa\n",
        "absolute,192.0.2.3,root,/keys/id_ed25519\n",
        "not-home,192.0.2.4,root,~other/key\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let home = std::path::Path::new("/home/tester");
    let context = CsvImportContext {
        home: Some(home),
        ..ctx(&[], &[], &[])
    };
    let rows = build_rows(&parsed, &context);
    let path_of =
        |index: usize| std::path::PathBuf::from(rows[index].key_path.clone().expect("有私钥路径"));
    assert_eq!(path_of(0), home.join(".ssh").join("id_ed25519"));
    assert_eq!(path_of(1), home.join(".ssh").join("id_rsa"));
    assert_eq!(rows[2].key_path.as_deref(), Some("/keys/id_ed25519"));
    assert_eq!(rows[3].key_path.as_deref(), Some("~other/key"));

    // 拿不到用户目录时原样保留，不猜
    let rows = build_rows(&parsed, &ctx(&[], &[], &[]));
    assert_eq!(rows[0].key_path.as_deref(), Some("~/.ssh/id_ed25519"));
}
#[test]
fn reuses_existing_key_identity_without_overwriting_passphrase_and_notes_it() {
    let identities = vec![sample_key_identity(7, "my-key", "/keys/id_ed25519")];
    let csv = concat!(
        "Label,Hostname,Username,Auth,KeyPath,Passphrase\n",
        "reused,192.0.2.1,root,key,/keys/./id_ed25519,change-me\n",
        "fresh-1,192.0.2.2,root,key,/keys/new_key,change-me-1\n",
        "fresh-2,192.0.2.3,root,key,/keys/new_key,change-me-2\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let context = ctx(&[], &identities, &[]);
    let rows = build_rows(&parsed, &context);
    let plan = plan_import(&rows, &[true, true, true], &context);

    assert_eq!(plan.rows[0].auth, PlanAuth::ExistingKey(7));
    assert!(plan.rows[0]
        .notes
        .contains(&CsvPlanNote::PassphraseNotOverwritten));

    assert_eq!(plan.rows[1].auth, PlanAuth::NewKey(0));
    assert_eq!(plan.rows[2].auth, PlanAuth::NewKey(0));
    assert_eq!(plan.key_identities.len(), 1);
    assert_eq!(
        plan.key_identities[0].passphrase.as_non_empty(),
        Some("change-me-1")
    );
    assert!(plan.rows[2]
        .notes
        .contains(&CsvPlanNote::PassphraseNotOverwritten));

    // Debug 输出绝不泄漏密码和口令。
    let debug = format!("{rows:?} {plan:?}");
    assert!(!debug.contains("change-me"), "Debug 泄漏了口令：{debug}");
}

#[test]
fn resolves_proxy_jump_in_file_existing_multihop_missing_and_cycle() {
    let existing = vec![sample_host(
        10,
        "ext-gw",
        Protocol::Ssh,
        "192.0.2.10",
        22,
        "ops",
    )];
    let csv = concat!(
        "Label,Hostname,Username,ProxyJump\n",
        "gw1,192.0.2.1,root,\n",
        "gw2,192.0.2.2,root,\n",
        "app,192.0.2.3,root,\"gw1, gw2\"\n",
        "via-ext,192.0.2.4,root,ext-gw\n",
        "missing,192.0.2.5,root,ghost\n",
        "loop-a,192.0.2.6,root,loop-b\n",
        "loop-b,192.0.2.7,root,loop-a\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let context = ctx(&existing, &[], &[]);
    let rows = build_rows(&parsed, &context);
    let plan = plan_import(&rows, &vec![true; rows.len()], &context);

    // 多级跳板 app -> gw2 -> gw1，且拓扑顺序 gw1 在 gw2 前、gw2 在 app 前。
    assert_eq!(plan.rows[2].jump, JumpTarget::Row(1));
    assert_eq!(plan.rows[1].jump, JumpTarget::Row(0));
    assert!(plan.rows[1]
        .notes
        .contains(&CsvPlanNote::Jump(PlanNote::WiredAsJump {
            via: "gw1".into()
        })));
    let pos = |idx: usize| plan.order.iter().position(|&x| x == idx).expect("在顺序中");
    assert!(pos(0) < pos(1) && pos(1) < pos(2));

    // 指向已有主机。
    assert_eq!(
        plan.rows[3].jump,
        JumpTarget::Existing {
            id: 10,
            name: "ext-gw".into()
        }
    );

    // 找不到跳板机。
    assert_eq!(plan.rows[4].jump, JumpTarget::None);
    assert!(plan.rows[4]
        .notes
        .contains(&CsvPlanNote::Jump(PlanNote::JumpNotFound("ghost".into()))));

    // 成环被拆掉。
    assert_eq!(plan.rows[5].jump, JumpTarget::None);
    assert!(plan.rows[5]
        .notes
        .contains(&CsvPlanNote::Jump(PlanNote::JumpLoop)));
}

#[test]
fn resolves_proxy_by_name_none_missing_and_disables_proxy_when_jump_is_set() {
    let proxies = vec![sample_proxy(42, "公司代理")];
    let csv = concat!(
        "Label,Hostname,Username,ProxyJump,Proxy\n",
        "gw,192.0.2.1,root,,公司代理\n",
        "direct,192.0.2.2,root,,none\n",
        "missing-p,192.0.2.3,root,,不存在\n",
        "default-p,192.0.2.4,root,,\n",
        "with-jump,192.0.2.5,root,gw,公司代理\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let context = ctx(&[], &[], &proxies);
    let rows = build_rows(&parsed, &context);
    let plan = plan_import(&rows, &vec![true; rows.len()], &context);

    assert_eq!(plan.rows[0].proxy_mode, ProxyMode::Custom);
    assert_eq!(plan.rows[0].proxy_id, Some(42));

    assert_eq!(plan.rows[1].proxy_mode, ProxyMode::None);
    assert_eq!(plan.rows[1].proxy_id, None);

    assert_eq!(plan.rows[2].proxy_mode, ProxyMode::Default);
    assert_eq!(plan.rows[2].proxy_id, None);
    assert!(plan.rows[2]
        .notes
        .contains(&CsvPlanNote::ProxyNotFound("不存在".into())));

    assert_eq!(plan.rows[3].proxy_mode, ProxyMode::Default);
    assert_eq!(plan.rows[3].proxy_id, None);

    // 有跳板机时照表单规则不用代理。
    assert_eq!(plan.rows[4].jump, JumpTarget::Row(0));
    assert_eq!(plan.rows[4].proxy_mode, ProxyMode::None);
    assert_eq!(plan.rows[4].proxy_id, None);
    assert!(plan.rows[4]
        .notes
        .contains(&CsvPlanNote::ProxyIgnoredWithJump));
}

// ---------- 落库：分组、凭据、回滚、同步通知 ----------

#[test]
fn imports_groups_password_and_key_credentials_and_hosts_in_one_transaction() {
    let db = Database::open_in_memory().expect("内存库");
    // 预先建一个顶层分组「生产」和一个代理「公司代理」，验证同名分组复用和代理关联。
    let prod = db
        .group_save(&GroupDraft {
            id: None,
            name: "生产".into(),
            parent_id: None,
            sort: 0,
        })
        .expect("建分组");
    let fallback = db
        .group_save(&GroupDraft {
            id: None,
            name: "默认导入".into(),
            parent_id: None,
            sort: 0,
        })
        .expect("建默认分组");
    let proxy = db
        .proxy_save(&ProxyDraft {
            id: None,
            name: "公司代理".into(),
            kind: ProxyKind::Socks5,
            host: "192.0.2.200".into(),
            port: 1080,
            username: None,
            secret: None,
        })
        .expect("建代理");

    let notified = Arc::new(AtomicUsize::new(0));
    let counter = notified.clone();
    db.set_change_listener(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });

    let csv = concat!(
        "Label,Group,Protocol,Hostname,Port,Username,Auth,Password,KeyPath,Passphrase,ProxyJump,Proxy,Tags,LegacyAlgorithms\n",
        "gw,生产/香港,ssh,192.0.2.10,22,root,password,change-me,,,,公司代理,跳板;生产,true\n",
        "app,生产/香港,ssh,192.0.2.20,2222,admin,key,,/keys/app_ed25519,change-me-pass,gw,,web,false\n",
        "sw,,telnet,192.0.2.30,,ops,password,change-me-tel,,,,,net,false\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let hosts = db.host_list().expect("列主机");
    let identities = db.identity_list().expect("列凭据");
    let proxies = db.proxy_list().expect("列代理");
    let context = ctx(&hosts, &identities, &proxies);
    let rows = build_rows(&parsed, &context);
    let selected = default_selection(&rows);
    let plan = plan_import(&rows, &selected, &context);

    let outcome = db
        .import_csv_hosts(&rows, &plan, Some(fallback.id))
        .expect("导入");
    assert_eq!(outcome.hosts_created, 3);
    // 复用已有「生产」，只新建了「香港」1 个分组。
    assert_eq!(outcome.groups_created, 1);
    // 2 条密码凭据 + 1 条私钥凭据 = 3 条。
    assert_eq!(outcome.identities_created, 3);
    // 整个批量导入只发一次同步通知。
    assert_eq!(notified.load(Ordering::SeqCst), 1);

    let groups = db.group_list().expect("列分组");
    let hk = groups
        .iter()
        .find(|g| g.name == "香港" && g.parent_id == Some(prod.id))
        .expect("应建出 生产/香港");

    let saved_hosts = db.host_list().expect("列主机");
    let gw = saved_hosts.iter().find(|h| h.name == "gw").expect("gw");
    let app = saved_hosts.iter().find(|h| h.name == "app").expect("app");
    let sw = saved_hosts.iter().find(|h| h.name == "sw").expect("sw");

    assert_eq!(gw.group_id, Some(hk.id));
    assert_eq!(gw.proxy_mode, ProxyMode::Custom);
    assert_eq!(gw.proxy_id, Some(proxy.id));
    assert_eq!(gw.tags, vec!["跳板", "生产"]);
    assert!(gw.legacy_algorithms);

    // 验证密码凭据名称和解密后的密码。
    let saved_ids = db.identity_list().expect("列凭据");
    let gw_pw = saved_ids
        .iter()
        .find(|i| Some(i.id) == gw.identity_id)
        .expect("gw 密码凭据");
    assert_eq!(gw_pw.name, "gw 的密码");
    assert_eq!(gw_pw.kind, IdentityKind::Password);
    let gw_login = db.host_login(gw.id).expect("解 gw 登录");
    assert_eq!(gw_login.auth.method, AuthMethod::Password);
    assert_eq!(gw_login.auth.password.as_deref(), Some("change-me"));

    // 验证私钥凭据路径与口令、跳板机、代理禁用。
    assert_eq!(app.group_id, Some(hk.id));
    assert_eq!(app.jump_host_id, Some(gw.id));
    assert_eq!(app.proxy_mode, ProxyMode::None);
    assert_eq!(app.proxy_id, None);
    let app_login = db.host_login(app.id).expect("解 app 登录");
    assert_eq!(app_login.auth.method, AuthMethod::Key);
    assert!(matches!(
        app_login.auth.key,
        Some(KeySource::File { ref path, passphrase: Some(ref pass) })
            if path == std::path::Path::new("/keys/app_ed25519") && pass == "change-me-pass"
    ));

    // 没写 Group 的行落进对话框选的默认分组。
    assert_eq!(sw.group_id, Some(fallback.id));
    assert_eq!(sw.protocol.protocol, Protocol::Telnet);
    assert_eq!(sw.port, 23);
    let sw_pw = saved_ids
        .iter()
        .find(|i| Some(i.id) == sw.identity_id)
        .expect("sw 密码凭据");
    assert_eq!(sw_pw.name, "sw 的密码");
}

#[test]
fn rolls_back_groups_credentials_and_hosts_when_a_later_row_fails() {
    let db = Database::open_in_memory().expect("内存库");
    let notified = Arc::new(AtomicUsize::new(0));
    let counter = notified.clone();
    db.set_change_listener(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });

    let csv = concat!(
        "Label,Group,Hostname,Username,Auth,Password,KeyPath\n",
        "h1,新建分组/子组,192.0.2.1,root,password,change-me,\n",
        "h2,新建分组/子组,192.0.2.2,root,key,,/keys/k1\n",
        "h3,新建分组/子组,192.0.2.3,root,password,change-me,\n",
    );
    let parsed = parse_csv(csv).expect("解析");
    let context = ctx(&[], &[], &[]);
    let mut rows = build_rows(&parsed, &context);
    let plan = plan_import(&rows, &[true, true, true], &context);

    // 破坏最后一行（计划之后才出错）：前面建的分组、凭据、主机都必须整体回滚。
    rows[2].port = 0;
    assert!(db.import_csv_hosts(&rows, &plan, None).is_err());
    assert!(db.host_list().expect("列主机").is_empty());
    assert!(db.group_list().expect("列分组").is_empty());
    assert!(db.identity_list().expect("列凭据").is_empty());
    assert_eq!(notified.load(Ordering::SeqCst), 0, "失败不通知同步");
}

// ---------- 导出、样板与往返一致性 ----------

#[test]
fn export_uses_bom_crlf_quotes_special_fields_excludes_passwords_and_skips_serial() {
    let db = Database::open_in_memory().expect("内存库");
    let inline_key = db
        .identity_save(&IdentityDraft {
            id: None,
            name: "inline-k".into(),
            kind: IdentityKind::KeyInline,
            key_path: None,
            secret: Some("fake-inline-key-body".into()),
            passphrase: None,
        })
        .expect("内嵌私钥");
    let pw = db
        .identity_save(&IdentityDraft {
            id: None,
            name: "h1 的密码".into(),
            kind: IdentityKind::Password,
            key_path: None,
            secret: Some("change-me-secret".into()),
            passphrase: None,
        })
        .expect("密码");

    db.host_save(&HostDraft {
        id: None,
        group_id: None,
        name: "web, \"edge\"".into(),
        host: "192.0.2.1".into(),
        port: 22,
        username: "root".into(),
        auth_method: AuthMethod::Password,
        identity_id: Some(pw.id),
        proxy_id: None,
        jump_host_id: None,
        proxy_mode: ProxyMode::None,
        tags: vec![" leading".into()],
        sort: 0,
        legacy_algorithms: false,
        protocol: None,
    })
    .expect("h1");
    db.host_save(&HostDraft {
        id: None,
        group_id: None,
        name: "inline-host".into(),
        host: "192.0.2.2".into(),
        port: 22,
        username: "root".into(),
        auth_method: AuthMethod::Key,
        identity_id: Some(inline_key.id),
        proxy_id: None,
        jump_host_id: None,
        proxy_mode: ProxyMode::Default,
        tags: vec![],
        sort: 0,
        legacy_algorithms: false,
        protocol: None,
    })
    .expect("inline");
    let mut serial_settings = ProtocolSettings::new(Protocol::Serial);
    serial_settings.serial.as_mut().expect("serial").device = "COM3".into();
    db.host_save_with_protocol(
        &HostDraft {
            id: None,
            group_id: None,
            name: "console".into(),
            host: String::new(),
            port: 0,
            username: String::new(),
            auth_method: AuthMethod::Password,
            identity_id: None,
            proxy_id: None,
            jump_host_id: None,
            proxy_mode: ProxyMode::None,
            tags: vec![],
            sort: 0,
            legacy_algorithms: false,
            protocol: None,
        },
        &serial_settings,
    )
    .expect("serial");

    let out = export_hosts_csv(
        &db.host_list().expect("h"),
        &db.group_list().expect("g"),
        &db.identity_list().expect("i"),
        &db.proxy_list().expect("p"),
    );
    assert_eq!(out.exported, 2);
    assert_eq!(out.skipped_serial, 1);
    assert!(
        out.csv.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]),
        "UTF-8 BOM"
    );
    assert!(out.csv.contains("\r\n"), "CRLF");
    let first_line = out
        .csv
        .trim_start_matches('\u{feff}')
        .split("\r\n")
        .next()
        .unwrap();
    assert!(!first_line.contains("Password"));
    assert!(!first_line.contains("Passphrase"));
    assert!(!out.csv.contains("change-me-secret"), "不得导出密码原文");
    assert!(
        out.csv.contains("\"web, \"\"edge\"\"\""),
        "含逗号和引号要转义"
    );
    assert!(out.csv.contains("\" leading\""), "首尾空格要加引号");

    // 内嵌私钥导出的 KeyPath 留空。
    let parsed = parse_csv(&out.csv).expect("能再解析");
    let inline_row = parsed
        .rows
        .iter()
        .find(|r| r.label == "inline-host")
        .expect("inline-host");
    assert_eq!(inline_row.key_path, "");
}

#[test]
fn export_and_reimport_into_empty_db_roundtrips_all_non_secret_fields() {
    let src = Database::open_in_memory().expect("源库");
    let g_root = src
        .group_save(&GroupDraft {
            id: None,
            name: "生产".into(),
            parent_id: None,
            sort: 0,
        })
        .expect("g1");
    let g_leaf = src
        .group_save(&GroupDraft {
            id: None,
            name: "新加坡".into(),
            parent_id: Some(g_root.id),
            sort: 0,
        })
        .expect("g2");
    let proxy = src
        .proxy_save(&ProxyDraft {
            id: None,
            name: "corp-socks".into(),
            kind: ProxyKind::Socks5,
            host: "192.0.2.250".into(),
            port: 1080,
            username: None,
            secret: None,
        })
        .expect("proxy");
    let key = src
        .identity_save(&IdentityDraft {
            id: None,
            name: "ops-key".into(),
            kind: IdentityKind::KeyFile,
            key_path: Some("/keys/ops_ed25519".into()),
            secret: Some("change-me-pass".into()),
            passphrase: None,
        })
        .expect("key");
    let pw = src
        .identity_save(&IdentityDraft {
            id: None,
            name: "bastion 的密码".into(),
            kind: IdentityKind::Password,
            key_path: None,
            secret: Some("change-me".into()),
            passphrase: None,
        })
        .expect("pw");

    let bastion = src
        .host_save(&HostDraft {
            id: None,
            group_id: Some(g_leaf.id),
            name: "bastion".into(),
            host: "192.0.2.10".into(),
            port: 2222,
            username: "root".into(),
            auth_method: AuthMethod::Password,
            identity_id: Some(pw.id),
            proxy_id: Some(proxy.id),
            jump_host_id: None,
            proxy_mode: ProxyMode::Custom,
            tags: vec!["gw".into(), "sg".into()],
            sort: 0,
            legacy_algorithms: true,
            protocol: None,
        })
        .expect("bastion");
    let _app = src
        .host_save(&HostDraft {
            id: None,
            group_id: Some(g_leaf.id),
            name: "app".into(),
            host: "2001:db8::20".into(),
            port: 22,
            username: "deploy".into(),
            auth_method: AuthMethod::Key,
            identity_id: Some(key.id),
            proxy_id: None,
            jump_host_id: Some(bastion.id),
            proxy_mode: ProxyMode::None,
            tags: vec!["web".into()],
            sort: 0,
            legacy_algorithms: false,
            protocol: None,
        })
        .expect("app");
    let _agent_host = src
        .host_save(&HostDraft {
            id: None,
            group_id: None,
            name: "ci".into(),
            host: "192.0.2.30".into(),
            port: 22,
            username: "runner".into(),
            auth_method: AuthMethod::Agent,
            identity_id: None,
            proxy_id: None,
            jump_host_id: None,
            proxy_mode: ProxyMode::None,
            tags: vec![],
            sort: 0,
            legacy_algorithms: false,
            protocol: None,
        })
        .expect("ci");
    let _telnet = src
        .host_save_with_protocol(
            &HostDraft {
                id: None,
                group_id: Some(g_root.id),
                name: "sw-1".into(),
                host: "192.0.2.40".into(),
                port: 2323,
                username: "admin".into(),
                auth_method: AuthMethod::Password,
                identity_id: None,
                proxy_id: None,
                jump_host_id: None,
                proxy_mode: ProxyMode::Default,
                tags: vec!["net".into()],
                sort: 0,
                legacy_algorithms: false,
                protocol: None,
            },
            &ProtocolSettings::new(Protocol::Telnet),
        )
        .expect("sw-1");

    let exported = export_hosts_csv(
        &src.host_list().expect("h"),
        &src.group_list().expect("g"),
        &src.identity_list().expect("i"),
        &src.proxy_list().expect("p"),
    );
    assert_eq!(exported.exported, 4);
    assert_eq!(exported.skipped_serial, 0);

    // 导入到空库（只预先建同名代理，用于验证代理关联往返一致）。
    let dst = Database::open_in_memory().expect("目标库");
    let dst_proxy = dst
        .proxy_save(&ProxyDraft {
            id: None,
            name: "corp-socks".into(),
            kind: ProxyKind::Socks5,
            host: "192.0.2.250".into(),
            port: 1080,
            username: None,
            secret: None,
        })
        .expect("目标代理");

    let parsed = parse_csv(&exported.csv).expect("解析导出文件");
    let dst_proxies = dst.proxy_list().expect("p");
    let context = ctx(&[], &[], &dst_proxies);
    let rows = build_rows(&parsed, &context);
    assert!(rows.iter().all(CsvRow::is_valid), "导出结果每行都应合法");
    let selected = default_selection(&rows);
    let plan = plan_import(&rows, &selected, &context);
    let outcome = dst
        .import_csv_hosts(&rows, &plan, None)
        .expect("导入目标库");
    assert_eq!(outcome.hosts_created, 4);
    assert_eq!(outcome.groups_created, 2);

    // 比较除密码/口令之外的全部业务字段。
    #[derive(Debug, PartialEq, Eq)]
    struct HostSnap {
        name: String,
        group_path: Vec<String>,
        protocol: Protocol,
        host: String,
        port: u16,
        username: String,
        auth_method: AuthMethod,
        key_path: Option<String>,
        jump_name: Option<String>,
        proxy_mode: ProxyMode,
        proxy_name: Option<String>,
        tags: Vec<String>,
        legacy_algorithms: bool,
    }
    let snapshot = |db: &Database| {
        let groups = db.group_list().expect("g");
        let hosts = db.host_list().expect("h");
        let idents = db.identity_list().expect("i");
        let proxies = db.proxy_list().expect("p");
        let mut items: Vec<HostSnap> = hosts
            .iter()
            .map(|h| {
                let mut g_path = Vec::new();
                let mut cur = h.group_id;
                while let Some(gid) = cur {
                    let g = groups.iter().find(|x| x.id == gid).unwrap();
                    g_path.push(g.name.clone());
                    cur = g.parent_id;
                }
                g_path.reverse();
                let key_path = h
                    .identity_id
                    .and_then(|id| idents.iter().find(|x| x.id == id))
                    .filter(|i| i.kind == IdentityKind::KeyFile)
                    .and_then(|i| i.key_path.clone());
                let jump_name = h
                    .jump_host_id
                    .and_then(|id| hosts.iter().find(|x| x.id == id))
                    .map(|j| j.name.clone());
                let proxy_name = h
                    .proxy_id
                    .and_then(|id| proxies.iter().find(|x| x.id == id))
                    .map(|p| p.name.clone());
                HostSnap {
                    name: h.name.clone(),
                    group_path: g_path,
                    protocol: h.protocol.protocol,
                    host: h.host.clone(),
                    port: h.port,
                    username: h.username.clone(),
                    auth_method: h.auth_method,
                    key_path,
                    jump_name,
                    proxy_mode: h.proxy_mode,
                    proxy_name,
                    tags: h.tags.clone(),
                    legacy_algorithms: h.legacy_algorithms,
                }
            })
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        items
    };

    assert_eq!(snapshot(&src), snapshot(&dst));
    assert_eq!(
        dst.host_list()
            .expect("h")
            .iter()
            .find(|h| h.name == "bastion")
            .unwrap()
            .proxy_id,
        Some(dst_proxy.id)
    );
}

#[test]
fn template_is_bom_crlf_has_three_valid_examples_and_imports_cleanly() {
    let tpl = hosts_csv_template();
    assert!(tpl.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]));
    assert!(tpl.contains("\r\n"));
    let header = tpl
        .trim_start_matches('\u{feff}')
        .split("\r\n")
        .next()
        .unwrap();
    assert!(header.contains("Password"));
    assert!(header.contains("Passphrase"));

    let parsed = parse_csv(&tpl).expect("样板应能解析");
    assert!(parsed.unknown_columns.is_empty());
    assert_eq!(parsed.rows.len(), 3);

    let context = ctx(&[], &[], &[]);
    let rows = build_rows(&parsed, &context);
    assert!(
        rows.iter().all(CsvRow::is_valid),
        "样板三行都应合法：{rows:?}"
    );
    assert_eq!(rows[0].group_path.len(), 2, "第一行带两级分组");
    assert!(!rows[0].tags.is_empty(), "第一行带标签");
    assert!(rows[0].has_password(), "第一行带密码");
    assert_eq!(rows[1].auth_method, AuthMethod::Key, "第二行私钥登录");
    assert_eq!(rows[2].protocol, Protocol::Telnet, "第三行 telnet");
    assert_eq!(rows[2].port, 23, "第三行端口留空默认 23");

    let plan = plan_import(&rows, &default_selection(&rows), &context);
    assert_eq!(plan.rows[1].jump, JumpTarget::Row(0), "第二行经第一行跳板");

    let db = Database::open_in_memory().expect("内存库");
    let outcome = db.import_csv_hosts(&rows, &plan, None).expect("样板导入");
    assert_eq!(outcome.hosts_created, 3);
}
