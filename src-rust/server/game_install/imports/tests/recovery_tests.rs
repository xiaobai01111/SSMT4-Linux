//! 恢复与普通导入共用实际的 Prefix 和收据，但只在测试库里重放逻辑登记。

use super::*;
use crate::server::metadata::{self, Item, Snapshot};

// 从实际业务行采集，覆盖写入器与恢复器对业务值的共同表示。
fn recovery_item(fixture: &Fixture) -> io::Result<Item> {
    let mut snapshot = Snapshot::default();
    recovery::capture(&fixture.data, &fixture.db, &mut snapshot)?;
    snapshot.items.pop().ok_or_else(|| invalid("测试缺少外部目录恢复记录"))
}

// 由调用者管理事务；磁盘证据回读失败时，恢复不得留下半条登记。
fn replay(fixture: &Fixture, item: &Item) -> io::Result<()> {
    let tx = fixture.db.unchecked_transaction().map_err(io::Error::other)?;
    recovery::restore(&fixture.data, &tx, item)?;
    let committed = tx.commit();
    committed.map_err(io::Error::other)
}

fn assert_preflight_reason(fixture: &Fixture, item: &Item, reason: &str) {
    let error = recovery::preflight(&fixture.data, item).unwrap_err();
    assert_eq!(recovery::reason_key(&error), Some(reason));
}

fn independent_binding(f: &Fixture, root: &Path) -> io::Result<Binding> {
    let source = source::Source::select(root)?;
    let token = "0123456789abcdef0123456789abcdef";
    // 该编号无法通过浮点数字无损往返；入口和启动策略也都必须保持原值。
    let binding = Binding {
        job_id: 9_007_199_254_740_993,
        folder: FOLDER.into(),
        root: source.path,
        root_id: source.id,
        channel: "official".into(),
        entry: ENTRY.into(),
        launcher: Some(PrefixLauncher { name: "示例启动器".into(), path: "Publisher.exe".into() }),
        workspace_token: Some(token.into()),
        receipt: None,
        drive_relative: None,
    };
    workspace::publish(&layout::game_root()?, &binding, token)?;
    binding.insert(&f.db, GAME)?;
    Ok(binding)
}

#[test]
fn recovery_keeps_exact_task_and_rejects_replaced_or_offline_source() -> Test {
    isolated("recovery_tests::recovery_keeps_exact_task_and_rejects_replaced_or_offline_source", |home| {
        let root = external_game(home)?;
        let original = Fixture::new()?;
        let binding = independent_binding(&original, &root)?;
        let status = binding.status(RuntimeMode::Proton)?;
        // Prefix 用户数据与外部正文都不在 SQLite 事务的写入范围内。
        write_fixture(&status.prefix.join("user.reg"), b"user data")?;
        let item = recovery_item(&original)?;
        assert_eq!(item.value["binding"]["jobId"], "9007199254740993");
        let mut unsupported = item.clone();
        unsupported.value["formatVersion"] = json!(2);
        assert!(recovery::preflight(&original.data, &unsupported).is_err());
        // 离线只妨碍重新登记，不得让已有可信记录被误判为删除。
        let missing = root.with_file_name("原目录离线");
        move_fixture(&root, &missing)?;
        assert_eq!(recovery_item(&original)?.value, item.value);
        assert!(recovery::preflight(&original.data, &item).is_err());
        // 同名目录且入口可读，仍不能继承原外盘的身份。
        let replacement = external_game(home)?;
        let target = Fixture::new()?;
        assert!(replay(&target, &item).is_err());
        assert!(lookup(&target.db, GAME)?.is_none());
        move_fixture(&replacement, &root.with_file_name("代换目录"))?;
        move_fixture(&missing, &root)?;
        // 仅原盘返回还不够，独立任务必须持有原工作区令牌。
        let marker = status.prefix.with_file_name(".ssmt4-import");
        let saved_marker = marker.with_extension("kept");
        move_fixture(&marker, &saved_marker)?;
        assert!(recovery::preflight(&original.data, &item).is_err());
        move_fixture(&saved_marker, &marker)?;

        // 数据库可读回不同的合法值时也不能保留本次 INSERT。
        target.db.execute_batch(
            "CREATE TRIGGER mutate_import AFTER INSERT ON game_directory_imports
            BEGIN UPDATE game_directory_imports SET entry='changed.exe' WHERE game_id=NEW.game_id; END;",
        )?;
        assert!(replay(&target, &item).is_err());
        assert!(lookup(&target.db, GAME)?.is_none());
        target.db.execute_batch("DROP TRIGGER mutate_import")?;
        recovery::preflight(&original.data, &item)?;
        replay(&target, &item)?;
        assert_eq!(target.binding()?, binding);
        assert_file_contents(&status.prefix.join("user.reg"), b"user data")?;
        assert_file_contents(&root.join("save.dat"), b"save")?;
        assert_eq!(fs::read_link(&status.game_dir)?, root);
        // 独立导入不得增加受管安装登记或取得卸载权限。
        assert!(registry::lookup(&target.db, GAME)?.is_none());
        Ok(())
    })
}

#[test]
fn recovery_requires_original_associated_launcher_receipt_and_registration() -> Test {
    isolated("recovery_tests::recovery_requires_original_associated_launcher_receipt_and_registration", |_| {
        let mut original = Fixture::new()?;
        managed_launcher(&original)?;
        let root = windows::drive_path(&original.data, JOB).join("Game Content");
        let created = fs::create_dir(&root);
        created?;
        original.bind(&root, "", Some(JOB))?;
        let item = recovery_item(&original)?;
        // 预检脱离活动数据库，但恢复不能凭磁盘收据凭空建立受管安装。
        recovery::preflight(&original.data, &item)?;
        let target = Fixture::new()?;
        assert!(replay(&target, &item).is_err());
        managed_launcher(&target)?;
        // 只移走收据，保留 Launcher 和 Prefix，排除路径缺失以外的原因。
        let receipt = original.data.join("Game").join(JOB.to_string()).join(layout::RECEIPT);
        let saved = receipt.with_extension("kept");
        move_fixture(&receipt, &saved)?;
        assert!(recovery::preflight(&original.data, &item).is_err());
        assert!(replay(&target, &item).is_err());
        assert!(lookup(&target.db, GAME)?.is_none());
        move_fixture(&saved, &receipt)?;
        replay(&target, &item)?;
        assert_eq!(target.binding()?, original.binding()?);
        assert!(!root.join(layout::RECEIPT).exists());
        Ok(())
    })
}

#[test]
fn normal_association_can_reconfirm_directory_without_restoring_missing_entry() -> Test {
    isolated("recovery_tests::normal_association_can_reconfirm_directory_without_restoring_missing_entry", |home| {
        let (mut original, root) = launcher_fixture(home)?;
        original.bind(&root, ENTRY, Some(JOB))?;
        fs::remove_file(root.join(ENTRY))?;
        // 正常关联可只确认目录，旧入口依然保留供用户更正；恢复不可借此跳过入口核验。
        original.bind(&root, "", Some(JOB))?;
        let status = original.binding()?.status(RuntimeMode::Proton)?;
        assert_eq!((status.entry.as_str(), status.state), (ENTRY, ImportState::MissingEntry));
        let item = recovery_item(&original)?;
        let target = Fixture::new()?;
        managed_launcher(&target)?;
        assert_preflight_reason(&original, &item, "dataRecovery.reason.importMissingEntry");
        assert_issue(replay(&target, &item), "GAME_IMPORT_MISSING_ENTRY");
        symlink(root.join("save.dat"), root.join(ENTRY))?;
        assert_preflight_reason(&original, &item, "dataRecovery.reason.importUnknown");
        assert_issue(replay(&target, &item), "GAME_IMPORT_STATUS_UNKNOWN");
        assert!(lookup(&target.db, GAME)?.is_none());
        Ok(())
    })
}

#[test]
fn explicit_entry_and_profile_commit_together() -> Test {
    isolated("recovery_tests::explicit_entry_and_profile_commit_together", |home| {
        let root = external_game(home)?;
        let mut f = Fixture::new()?;
        let mut expected = json!({"launch":{"executable":"/old.exe","migotoEnabled":true,"prefix":"/custom"},"other":{"keep":1}});
        let inserted = f.db.execute("INSERT INTO game_launch_profiles VALUES(?1,?2)", params![GAME, expected.to_string()])?;
        assert_eq!(inserted, 1);
        let profile = |f: &Fixture| crate::server::game_launch::profile::load(&f.db, GAME)?.ok_or_else(|| invalid("原配置丢失"));
        // 首次就明确指定多级入口，应当只改变已有手动路径。
        f.bind(&root, ENTRY, None)?;
        expected["launch"]["executable"] = json!(root.join(ENTRY));
        assert_eq!(profile(&f)?, expected);
        write_fixture(&root.join("Other.exe"), b"second")?;
        // 模拟入口已核验、配置已暂写，但登记行随后拒绝更新。
        f.db.execute_batch("CREATE TRIGGER reject_change BEFORE UPDATE ON game_directory_imports BEGIN SELECT RAISE(ABORT, 'stop'); END")?;
        assert!(f.bind(&root, "Other.exe", None).is_err());
        assert_eq!(f.binding()?.entry, ENTRY);
        assert_eq!(profile(&f)?, expected);
        Ok(())
    })
}

#[test]
fn recovery_receipts_track_correction_and_allow_offline_unlink() -> Test {
    isolated("recovery_tests::recovery_receipts_track_correction_and_allow_offline_unlink", |home| {
        let session = metadata::Session::start()?;
        assert!(metadata::initialized()?, "{}", session.reason());
        let root = external_game(home)?;
        let mut f = Fixture::new()?;
        f.bind(&root, ENTRY, None)?;
        let state = f.binding()?.status(RuntimeMode::Proton)?;
        write_fixture(&root.join("Correct.exe"), b"correct")?;
        write_fixture(&root.join("Untrusted.exe"), b"untrusted")?;
        let edited = f.db.execute("UPDATE game_directory_imports SET entry='Untrusted.exe' WHERE game_id=?1", [GAME])?;
        // 一个可运行但未经本程序保存的入口不能伪造事务前态。
        assert_eq!(edited, 1);
        assert!(f.bind(&root, "Correct.exe", None).is_err());
        assert_eq!(f.binding()?.entry, "Untrusted.exe");
        let reverted = f.db.execute("UPDATE game_directory_imports SET entry=?1 WHERE game_id=?2", params![ENTRY, GAME])?;
        assert_eq!(reverted, edited);
        // 纠正合法前态后应能继续提交，失败的尝试不能占用待确认位置。
        f.bind(&root, "Correct.exe", None)?;
        // 模拟用户拔盘：不借用正文可用性判断解除映射的权限。
        let missing = root.with_file_name("原目录离线");
        move_fixture(&root, &missing)?;
        let job_id = f.binding()?.job_id;
        forget(&mut f.db, GAME, job_id)?;
        assert!(lookup(&f.db, GAME)?.is_none());
        assert!(!state.game_dir.is_symlink());
        assert!(state.prefix.is_dir());
        assert_file_contents(&missing.join("Correct.exe"), b"correct")?;
        // 正常再绑定只能从已确认的空头发布，不能沿用已解除的旧代次。
        move_fixture(&missing, &root)?;
        f.bind(&root, ENTRY, None)?;
        assert_ne!(f.binding()?.job_id, job_id);
        Ok(())
    })
}
