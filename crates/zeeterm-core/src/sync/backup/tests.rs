use super::*;
use crate::store::Database;
use crate::sync::apply::apply_snapshot;
use crate::sync::package::{HostRecord, SyncSnapshot};
use crate::sync::sealer::TestSealer;

fn temp_dir(name: &str) -> crate::test_util::TestDir {
    crate::test_util::TestDir::new(&format!("sync-backup-{name}"))
}

fn snapshot_with_host(name: &str) -> SyncSnapshot {
    let mut snapshot = SyncSnapshot::empty("dev-a", 1_700_000_000);
    snapshot.hosts.push(HostRecord {
        uid: "h1".to_owned(),
        group_uid: None,
        name: name.to_owned(),
        host: "web1.example.internal".to_owned(),
        port: 22,
        username: "root".to_owned(),
        auth_method: "password".to_owned(),
        identity_uid: None,
        proxy_uid: None,
        jump_host_uid: None,
        proxy_mode: "default".to_owned(),
        tags: Vec::new(),
        sort: 0,
        legacy_algorithms: false,
        protocol: "ssh".to_owned(),
        x11_forwarding: false,
        protocol_options: None,
        created_at: 1,
        updated_at: 1,
        device_id: "dev-a".to_owned(),
    });
    snapshot
}

#[test]
fn backups_are_dpapi_sealed_and_listed_newest_first() {
    let dir = temp_dir("list");
    let sealer = TestSealer(7);
    let store = BackupStore::new(&dir, &sealer);
    let info = store
        .create(
            &snapshot_with_host("web-1"),
            &Default::default(),
            None,
            1_760_000_000,
            20,
            Some("0.1.0"),
        )
        .expect("备份");
    let bytes = std::fs::read(&info.path).expect("读备份");
    assert_eq!(&bytes[..2], b"T\x07", "必须是本机封装后的密文");
    assert!(
        !String::from_utf8_lossy(&bytes).contains("web-1"),
        "备份里不能出现明文"
    );

    let loaded = store.load(Path::new(&info.path)).expect("读回");
    assert_eq!(loaded.snapshot.hosts[0].name, "web-1");
    assert_eq!(loaded.app_version.as_deref(), Some("0.1.0"));

    let more = store
        .create(
            &snapshot_with_host("web-2"),
            &Default::default(),
            None,
            1_760_000_100,
            20,
            None,
        )
        .expect("第二份");
    let list = store.list().expect("列表");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].path, more.path, "最新的在前");
    assert_eq!(list[1].path, info.path);
}

#[test]
fn retention_keeps_twenty_and_never_touches_other_files() {
    let dir = temp_dir("retention");
    let sealer = TestSealer(1);
    let store = BackupStore::new(&dir, &sealer);
    std::fs::write(dir.join("notes.txt"), b"keep me").expect("别的文件");
    std::fs::write(dir.join("zeeterm-backup-not-a-time.bin"), b"keep me too")
        .expect("像备份的文件");
    std::fs::create_dir_all(dir.join("zeeterm-backup-20200101-000000.bin")).expect("目录");

    for index in 0..25i64 {
        store
            .create(
                &snapshot_with_host(&format!("web-{index}")),
                &Default::default(),
                None,
                1_700_000_000 + index,
                20,
                None,
            )
            .expect("备份");
    }
    let list = store.list().expect("列表");
    assert_eq!(list.len(), 20, "最多保留 20 份");
    assert!(
        !list.iter().any(|info| info.stamp == "20231114-221320"),
        "最早的 5 份应该被删"
    );
    assert!(dir.join("notes.txt").exists());
    assert!(dir.join("zeeterm-backup-not-a-time.bin").exists());
    assert!(dir.join("zeeterm-backup-20200101-000000.bin").is_dir());
}

#[test]
fn restore_backs_up_current_state_before_overwriting() {
    let dir = temp_dir("restore");
    let sealer = TestSealer(9);
    let store = BackupStore::new(&dir, &sealer);
    let db = Database::open_in_memory().expect("内存库");

    // 当前状态：一台叫 current 的主机。
    let mut current = snapshot_with_host("current");
    current.hosts[0].uid = "h-current".to_owned();
    current.hosts[0].device_id = "dev-a".to_owned();
    apply_snapshot(&db, &current, &sealer, None, &[], 1).expect("铺当前状态");

    // 备份里是另一台叫 restored 的主机。
    let mut restored = snapshot_with_host("restored");
    restored.hosts[0].uid = "h-restored".to_owned();
    let info = store
        .create(
            &restored,
            &Default::default(),
            None,
            1_750_000_000,
            20,
            None,
        )
        .expect("备份");

    let report = store
        .restore(&db, "dev-a", None, Path::new(&info.path), 1_760_000_000)
        .expect("恢复");
    let hosts = db.host_list().expect("列主机");
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].name, "restored");

    // 恢复前自动备份的那份里还是 current。
    let safety = store
        .load(Path::new(&report.safety_backup.path))
        .expect("读安全备份");
    assert_eq!(safety.snapshot.hosts[0].name, "current");
    assert!(store.list().unwrap().len() >= 2);
}

#[test]
fn corrupt_backup_is_reported_not_silently_ignored() {
    let dir = temp_dir("corrupt");
    let sealer = TestSealer(3);
    let store = BackupStore::new(&dir, &sealer);
    let path = dir.join("zeeterm-backup-20260101-000000.bin");
    std::fs::write(&path, b"garbage").expect("写坏文件");
    assert!(store.load(&path).is_err());
}

#[test]
fn upgrade_backup_runs_once_per_version() {
    let dir = temp_dir("upgrade");
    let sealer = TestSealer(5);
    let store = BackupStore::new(&dir, &sealer);
    let db = Database::open_in_memory().expect("内存库");
    add_group(&db, "生产");

    let first = store
        .backup_after_upgrade_if_needed(&db, "dev-a", None, "0.1.0", 1_760_000_000)
        .expect("首次");
    assert!(first.is_some());
    let again = store
        .backup_after_upgrade_if_needed(&db, "dev-a", None, "0.1.0", 1_760_000_100)
        .expect("同版本");
    assert!(again.is_none(), "同一个版本只备份一次");
    let upgraded = store
        .backup_after_upgrade_if_needed(&db, "dev-a", None, "0.2.0", 1_760_000_200)
        .expect("升级");
    assert!(upgraded.is_some(), "版本变了要再备份");
    assert_eq!(store.list().unwrap().len(), 2);
}

fn add_group(db: &Database, name: &str) {
    db.group_save(&crate::model::GroupDraft {
        id: None,
        name: name.to_owned(),
        parent_id: None,
        sort: 0,
    })
    .expect("建分组");
}

#[test]
fn an_empty_library_skips_the_upgrade_backup_but_remembers_the_version() {
    let dir = temp_dir("upgrade-empty");
    let sealer = TestSealer(5);
    let store = BackupStore::new(&dir, &sealer);
    let db = Database::open_in_memory().expect("内存库");

    // 全新安装第一次启动：库是空的，不备份、不建 backups 目录。
    let first = store
        .backup_after_upgrade_if_needed(&db, "dev-a", None, "0.1.0", 1_760_000_000)
        .expect("空库");
    assert!(first.is_none());
    assert!(store.list().unwrap().is_empty(), "不能占一个备份名额");
    assert!(!dir.join("backups").exists());

    // 版本已经记下：之后同一版本里有了数据，不算“升级”，不补备份。
    add_group(&db, "生产");
    let same = store
        .backup_after_upgrade_if_needed(&db, "dev-a", None, "0.1.0", 1_760_000_100)
        .expect("同版本");
    assert!(same.is_none());
    assert!(store.list().unwrap().is_empty());

    // 真正升级到新版本时，有数据了，要备份。
    let upgraded = store
        .backup_after_upgrade_if_needed(&db, "dev-a", None, "0.2.0", 1_760_000_200)
        .expect("升级");
    assert!(upgraded.is_some());
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn any_kind_of_record_makes_the_library_worth_backing_up() {
    use crate::model::{
        AuthMethod, HostDraft, IdentityDraft, IdentityKind, ProxyDraft, ProxyKind, ProxyMode,
    };
    type AddRecord = Box<dyn Fn(&Database)>;
    let cases: Vec<(&str, AddRecord)> = vec![
        ("分组", Box::new(|db| add_group(db, "g"))),
        (
            "主机",
            Box::new(|db| {
                db.host_save(&HostDraft {
                    protocol: None,
                    id: None,
                    group_id: None,
                    name: "h".to_owned(),
                    host: "h.example.internal".to_owned(),
                    port: 22,
                    username: "root".to_owned(),
                    auth_method: AuthMethod::Password,
                    identity_id: None,
                    proxy_id: None,
                    jump_host_id: None,
                    proxy_mode: ProxyMode::Default,
                    tags: Vec::new(),
                    sort: 0,
                    legacy_algorithms: false,
                })
                .expect("建主机");
            }),
        ),
        (
            "凭据",
            Box::new(|db| {
                db.identity_save(&IdentityDraft {
                    id: None,
                    name: "i".to_owned(),
                    kind: IdentityKind::Agent,
                    key_path: None,
                    secret: None,
                    passphrase: None,
                })
                .expect("建凭据");
            }),
        ),
        (
            "代理",
            Box::new(|db| {
                db.proxy_save(&ProxyDraft {
                    id: None,
                    name: "p".to_owned(),
                    kind: ProxyKind::Socks5,
                    host: "127.0.0.1".to_owned(),
                    port: 1080,
                    username: None,
                    secret: None,
                })
                .expect("建代理");
            }),
        ),
    ];
    for (label, add) in cases {
        let dir = temp_dir("upgrade-kind");
        let sealer = TestSealer(5);
        let store = BackupStore::new(&dir, &sealer);
        let db = Database::open_in_memory().expect("内存库");
        add(&db);
        let info = store
            .backup_after_upgrade_if_needed(&db, "dev-a", None, "0.1.0", 1_760_000_000)
            .expect("备份");
        assert!(info.is_some(), "只有{label}也要备份");
    }
}

#[test]
fn settings_alone_do_not_count_as_data() {
    let dir = temp_dir("upgrade-settings");
    let sealer = TestSealer(5);
    let store = BackupStore::new(&dir, &sealer);
    let db = Database::open_in_memory().expect("内存库");
    db.setting_set("ui_theme", "\"dark\"").expect("设置");
    let info = store
        .backup_after_upgrade_if_needed(&db, "dev-a", None, "0.1.0", 1_760_000_000)
        .expect("只有设置");
    assert!(info.is_none(), "没有分组 / 主机 / 凭据 / 代理就不备份");
}

fn make_backup(store: &BackupStore<'_>, now: i64, keep: usize) -> Result<BackupInfo, SyncError> {
    store.create(
        &snapshot_with_host("web-1"),
        &Default::default(),
        None,
        now,
        keep,
        None,
    )
}

/// 回归：某份旧备份删不掉时，其余的照样删，错误最后报出来（prune 自己）。
#[test]
fn prune_keeps_going_past_a_file_it_cannot_remove() {
    let dir = temp_dir("prune-continues");
    let sealer = TestSealer(1);
    let store = BackupStore::new(&dir, &sealer);
    for index in 0..4i64 {
        make_backup(&store, 1_700_000_000 + index, 20).expect("备份");
    }
    let stuck = store.list().expect("列表").pop().expect("最旧的一份").path;
    let result = store.prune_with(1, &[], &|path| {
        if path == Path::new(&stuck) {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        } else {
            std::fs::remove_file(path)
        }
    });
    assert!(result.is_err(), "第一个错误要报出来");
    let left = store.list().expect("列表");
    assert_eq!(
        left.len(),
        2,
        "删不掉的那份留着，其余超额的都删了：{left:?}"
    );
    assert!(left.iter().any(|info| info.path == stuck));
}

/// 回归：清理旧备份失败不能让创建备份（也就是同步 / 恢复）失败。
/// Windows 上"旧备份被别的程序占着"可以用不共享的句柄真实复现；其他平台删文件不受占用影响。
#[cfg(windows)]
#[test]
fn a_locked_old_backup_does_not_fail_creating_a_new_one() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = temp_dir("prune-locked");
    let sealer = TestSealer(1);
    let store = BackupStore::new(&dir, &sealer);
    let oldest = make_backup(&store, 1_700_000_000, 2).expect("第一份");
    make_backup(&store, 1_700_000_001, 2).expect("第二份");
    // share_mode(0)：别的句柄（包括删除）都不让进，和杀软占着文件一样。
    let _lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&oldest.path)
        .expect("占住最旧的备份");

    let newest = make_backup(&store, 1_700_000_002, 2).expect("旧备份清理失败，新备份仍然算成功");
    assert!(Path::new(&newest.path).is_file());
    assert!(Path::new(&oldest.path).is_file(), "占着的那份删不掉，留着");
}

/// 回归（U58 复查）：改名前写的 `zssh-backup-*.bin` 升级后仍在恢复列表里、能读能恢复，
/// 照常参与轮转；新备份一律用新名。
#[test]
fn backups_written_before_the_rename_are_still_listed_and_restorable() {
    let dir = temp_dir("legacy-prefix");
    let sealer = TestSealer(4);
    let store = BackupStore::new(&dir, &sealer);
    let old = make_backup(&store, 1_760_000_000, 20).expect("旧备份");
    let legacy_name = old.name.replacen("zeeterm-backup-", "zssh-backup-", 1);
    let legacy_path = dir.join("backups").join(&legacy_name);
    std::fs::rename(&old.path, &legacy_path).expect("改成旧名");

    let fresh = make_backup(&store, 1_760_000_100, 20).expect("新备份");
    assert!(fresh.name.starts_with("zeeterm-backup-"), "新备份用新名");

    let list = store.list().expect("列表");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, fresh.name, "最新的在前");
    assert_eq!(list[1].name, legacy_name);
    let checked = store
        .check_path(&legacy_path)
        .expect("旧名备份能通过路径校验");
    let loaded = store.load(&checked).expect("旧名备份能读");
    assert_eq!(loaded.snapshot.hosts[0].name, "web-1");

    // 轮转：只留 1 份时，旧名那份最老，被清掉。
    make_backup(&store, 1_760_000_200, 1).expect("再备份");
    assert!(!legacy_path.exists(), "旧名备份照常参与轮转");
    assert_eq!(store.list().expect("列表").len(), 1);
}

/// 只在测试里用：第 `fail_from` 次（从 0 数）及以后的 `open` 都失败，模拟「安全备份写好了却读不出来」。
struct FlakySealer {
    inner: TestSealer,
    opens: std::sync::atomic::AtomicUsize,
    fail_from: std::sync::atomic::AtomicUsize,
}

impl FlakySealer {
    fn new(key: u8) -> Self {
        Self {
            inner: TestSealer(key),
            opens: std::sync::atomic::AtomicUsize::new(0),
            fail_from: std::sync::atomic::AtomicUsize::new(usize::MAX),
        }
    }

    /// 从下一次之后（允许再成功 `allowed` 次）开始全部失败。
    fn fail_after(&self, allowed: usize) {
        use std::sync::atomic::Ordering;
        self.fail_from.store(
            self.opens.load(Ordering::SeqCst) + allowed,
            Ordering::SeqCst,
        );
    }
}

impl crate::sync::sealer::SecretSealer for FlakySealer {
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, SyncError> {
        self.inner.seal(plaintext)
    }

    fn open(&self, blob: &[u8]) -> Result<Vec<u8>, SyncError> {
        use std::sync::atomic::Ordering;
        let n = self.opens.fetch_add(1, Ordering::SeqCst);
        if n >= self.fail_from.load(Ordering::SeqCst) {
            return Err(SyncError::InvalidData(crate::error::Reason::text(
                "模拟：密文读不出来".to_owned(),
            )));
        }
        self.inner.open(blob)
    }
}

/// U79 D1：系统时间往回调过（新备份的文件名时间比已有的都早）：保留 1 份和 5 份时，
/// 刚写的那份都不能被清理删掉，返回的大小也不能是 0。
#[test]
fn a_backup_written_with_an_earlier_clock_is_never_pruned_away() {
    for keep in [1usize, 5] {
        let dir = temp_dir(&format!("clock-back-{keep}"));
        let sealer = TestSealer(2);
        let store = BackupStore::new(&dir, &sealer);
        for index in 0..5i64 {
            make_backup(&store, 1_800_000_000 + index, 20).expect("时间更晚的备份");
        }
        let fresh = make_backup(&store, 1_700_000_000, keep).expect("时钟回拨后的备份");
        assert!(
            Path::new(&fresh.path).is_file(),
            "keep={keep}：刚写的那份被当成最旧的删掉了"
        );
        assert!(fresh.size > 0, "keep={keep}：大小不能当 0");
        let list = store.list().expect("列表");
        assert!(
            list.iter().any(|info| info.path == fresh.path),
            "keep={keep}：{list:?}"
        );
        assert_eq!(list.len(), keep, "keep={keep}：其余仍按顺序清理：{list:?}");
    }
}

/// U79 D1：写完以后文件不见了 / 大小是 0：返回错误，不能当成功。
#[test]
fn a_backup_that_vanished_or_is_empty_after_writing_is_an_error() {
    let dir = temp_dir("vanished");
    std::fs::create_dir_all(&dir).unwrap();
    let missing = dir.join("zeeterm-backup-20260101-000000.bin");
    assert!(BackupStore::written_size(&missing).is_err(), "不见了要报错");
    let empty = dir.join("zeeterm-backup-20260101-000001.bin");
    std::fs::write(&empty, b"").unwrap();
    assert!(BackupStore::written_size(&empty).is_err(), "空文件要报错");
    let ok = dir.join("zeeterm-backup-20260101-000002.bin");
    std::fs::write(&ok, b"sealed").unwrap();
    assert_eq!(BackupStore::written_size(&ok).expect("正常"), 6);
}

/// U79 D1：恢复之前做的安全备份读不出来：中止恢复，数据库一点不动。
#[test]
fn restore_aborts_and_keeps_the_database_when_the_safety_backup_is_unreadable() {
    let dir = temp_dir("restore-unreadable-safety");
    let sealer = FlakySealer::new(9);
    let store = BackupStore::new(&dir, &sealer);
    let db = Database::open_in_memory().expect("内存库");
    let mut current = snapshot_with_host("current");
    current.hosts[0].uid = "h-current".to_owned();
    apply_snapshot(&db, &current, &sealer, None, &[], 1).expect("铺当前状态");
    let mut restored = snapshot_with_host("restored");
    restored.hosts[0].uid = "h-restored".to_owned();
    let info = store
        .create(
            &restored,
            &Default::default(),
            None,
            1_750_000_000,
            20,
            None,
        )
        .expect("备份");

    // 读要恢复的那份可以；之后（读回安全备份）全部失败。
    sealer.fail_after(1);
    let result = store.restore(&db, "dev-a", None, Path::new(&info.path), 1_760_000_000);
    assert!(result.is_err(), "安全备份读不出来必须中止");
    let hosts = db.host_list().expect("列主机");
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].name, "current", "数据库不能被改");
}

/// U79 D1：恢复旧备份时（保留 1 份），正在恢复的那份不能被这次清理删掉。
#[test]
fn restoring_an_old_backup_never_prunes_the_backup_being_restored() {
    let dir = temp_dir("restore-keeps-source");
    let sealer = TestSealer(6);
    let store = BackupStore::new(&dir, &sealer);
    let db = Database::open_in_memory().expect("内存库");
    db.setting_set(crate::store::settings::SYNC_BACKUP_KEEP_KEY, "1")
        .expect("只留 1 份");
    let mut current = snapshot_with_host("current");
    current.hosts[0].uid = "h-current".to_owned();
    apply_snapshot(&db, &current, &sealer, None, &[], 1).expect("铺当前状态");
    let mut old = snapshot_with_host("old");
    old.hosts[0].uid = "h-old".to_owned();
    let info = store
        .create(&old, &Default::default(), None, 1_750_000_000, 1, None)
        .expect("旧备份");

    let report = store
        .restore(&db, "dev-a", None, Path::new(&info.path), 1_760_000_000)
        .expect("恢复");
    assert!(
        Path::new(&info.path).is_file(),
        "正在恢复的那份被清理删掉了"
    );
    assert!(Path::new(&report.safety_backup.path).is_file());
}

/// U79 F5：只保留 1 份时，新备份为空、消失、解不开三种情况：
/// 都不清理原来好的那份，也不留下坏的新备份。
#[test]
fn a_bad_new_backup_never_prunes_the_existing_one_and_leaves_no_broken_file() {
    #[derive(Clone, Copy)]
    enum Fault {
        Empty,
        Vanish,
        Unreadable,
    }
    for fault in [Fault::Empty, Fault::Vanish, Fault::Unreadable] {
        let dir = temp_dir(&format!("f5-keep1-{}", fault as u8));
        let sealer = TestSealer(7);
        let store = BackupStore::new(&dir, &sealer);
        let good = make_backup(&store, 1_750_000_000, 1).expect("已有好备份");
        let good_bytes = std::fs::read(&good.path).expect("读原备份");

        let err = store
            .create_with_hook(
                &snapshot_with_host("new"),
                &Default::default(),
                None,
                1_760_000_000,
                1,
                None,
                &[],
                matches!(fault, Fault::Unreadable),
                Some(&|written| match fault {
                    Fault::Empty => std::fs::write(written, b"").unwrap(),
                    Fault::Vanish => std::fs::remove_file(written).unwrap(),
                    Fault::Unreadable => std::fs::write(written, b"corrupted-blob").unwrap(),
                }),
            )
            .expect_err("坏的新备份必须报错");
        let _ = err;

        let remaining = store.list().expect("列备份");
        assert_eq!(
            remaining.len(),
            1,
            "只能剩下原来的好备份，不能清理旧的也不能留下坏的：{remaining:?}"
        );
        assert_eq!(remaining[0].path, good.path);
        assert_eq!(std::fs::read(&good.path).unwrap(), good_bytes);
        store.load(Path::new(&good.path)).expect("原备份仍可读");
    }
}
