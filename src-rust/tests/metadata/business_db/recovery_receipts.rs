//! 通过离线助手验证人工计划与未决业务回执的边界。
use super::super::{move_fixture, read_fixture};
use super::{Home, Result, close_fixture, db, initialized, row};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::Path;

const KEYS: [&str; 2] = ["first", "second"];
const SAVE_FIRST: &[&str] = &["ui-game-profile", "save", KEYS[0]];

fn prepare_mixed_delete(h: &Home, path: &Path, index: &Connection) -> Result {
    let live = Connection::open(path)?;
    // 用真实写者产生两个可信头，不直接制造无法回读的测试摘要。
    for key in KEYS {
        let registered = live.execute("INSERT INTO game_resources VALUES(?1,?1,?1,'1','','','','[]','','','')", [key])?;
        assert_eq!(registered, 1);
        h.ok(&["ui-game-profile", "save", key], Some(&json!({"info":{"name":key}})))?;
    }
    // 一项已删除，一项仍是可信前态：切勿发布半组或要求重写未变化的成员。
    let pending = index.execute(
        "INSERT INTO receipts(id,kind,key,before,after)
         SELECT 'pending-pair',kind,key,current,NULL FROM heads
         WHERE kind='game_launch_profiles' AND key IN (?1,?2)",
        KEYS,
    )?;
    assert_eq!(pending, 2);
    let deleted = live.execute("DELETE FROM game_launch_profiles WHERE game_id=?1", [KEYS[0]])?;
    assert_eq!(deleted, 1);
    // 助手必须从已关闭、已经提交的另一个连接独立观察现场。
    close_fixture(live)?;
    Ok(())
}

fn assert_counts(path: &Path, index: &Connection, expected: (i64, i64)) -> Result {
    // 同时检查业务卷与索引；只看拒绝的退出码抓不到部分发布。
    let physical = Connection::open(path)?;
    let profiles: i64 = physical.query_row("SELECT count(*) FROM game_launch_profiles WHERE game_id IN (?1,?2)", KEYS, |r| r.get(0))?;
    let receipts = pending_profiles(index)?;
    assert_eq!((profiles, receipts), expected);
    Ok(())
}

fn pending_profiles(index: &Connection) -> rusqlite::Result<i64> {
    let count = index.query_row("SELECT count(*) FROM receipts WHERE kind='game_launch_profiles'", [], |r| r.get(0))?;
    Ok(count)
}

fn choice(report: &Value, key: &str, action: &str) -> Value {
    // 计划网关接收报告里的项目身份，不使用游戏名直接替代恢复凭据。
    json!({"id":row(report, "game_launch_profiles", key)["id"], "action":action})
}

fn full(report: &Value) -> Value {
    // 同一组的已删除记录要还原；另一条既有记录明确原样保留。
    json!({"reportId":report["reportId"], "items":[choice(report, KEYS[0], "restore"), choice(report, KEYS[1], "keep")]})
}

#[test]
fn recovery_must_select_the_whole_pending_receipt_before_publishing() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    prepare_mixed_delete(&h, &path, &index)?;
    let report = h.check()?;
    let changed = row(&report, "game_launch_profiles", KEYS[0]);
    let keep = row(&report, "game_launch_profiles", KEYS[1]);
    assert_eq!(changed["receiptState"], "conflict");
    assert_eq!(keep["receiptGroup"], changed["receiptGroup"]);
    assert_eq!(keep["actions"], json!(["keep"]));
    // 单项请求即使方向正确也不能让半组进入可发布状态。
    let partial = json!({"reportId":report["reportId"],"items":[choice(&report, KEYS[0], "restore")]});
    assert!(!h.run(&["ui-metadata", "plan"], Some(&partial))?.status.success());
    assert_eq!(h.json(&["ui-metadata", "status"])?["pending"], false);
    assert_counts(&path, &index, (1, 2))?;

    // 即便逻辑值相同，保留动作也不得重新序列化业务行或为它分配新代次。
    let physical = Connection::open(&path)?;
    let raw = r#"{ "info" : { "name" : "second" } }"#;
    physical.execute("UPDATE game_launch_profiles SET profile=?1 WHERE game_id=?2", (raw, KEYS[1]))?;
    close_fixture(physical)?;
    let report = h.check()?;
    let generation = row(&report, "game_launch_profiles", KEYS[1])["generation"].clone();
    h.ok(&["ui-metadata", "plan"], Some(&full(&report)))?;
    h.ok(&["ui-metadata", "cancel"], None)?;
    // 取消不修改业务字节；下一份报告重新签发完整的两项授权。
    assert_counts(&path, &index, (1, 2))?;
    let report = h.check()?;
    let request = full(&report);
    h.ok(&["ui-metadata", "plan"], Some(&request))?;
    h.repeat_selection(&request, &h.json(&["ui-metadata", "status"])?["planProgress"])?;
    assert_counts(&path, &index, (1, 2))?;
    // 只有真正启动发布后才应看到两行业务记录与零未结回执。
    h.ok(&[], None)?;
    assert_counts(&path, &index, (2, 0))?;
    assert_eq!(h.json(&["ui-metadata", "status"])?["pending"], false);
    assert_eq!(row(&h.check()?, "game_launch_profiles", KEYS[1])["generation"], generation);
    let kept: String =
        Connection::open(&path)?.query_row("SELECT profile FROM game_launch_profiles WHERE game_id=?1", [KEYS[1]], |r| r.get(0))?;
    assert_eq!(kept, raw);
    // 成功重放保留事务标记与两项版本，不用空回执冒充再次发布。
    let settled = h.json(&["ui-metadata", "status"])?;
    let token = || {
        Connection::open(&path)?.query_row("SELECT token FROM metadata_recovery_commit WHERE singleton=1", [], |r| r.get::<_, String>(0))
    };
    let saved = token()?;
    let heads =
        || -> Result<_> { Ok((h.head_versions("game_launch_profiles", KEYS[0])?, h.head_versions("game_launch_profiles", KEYS[1])?)) };
    let versions = heads()?;
    h.repeat_selection(&request, &settled["planProgress"])?;
    h.ok(&["ui-metadata", "apply"], None)?;
    assert_eq!(heads()?, versions);
    assert_eq!(token()?, saved, "重复请求不能再次提交业务事务");
    assert_counts(&path, &index, (2, 0))?;
    // 幂等重放不应卡住之后的正常保存，也不在该键上多加一个世代。
    h.ok(&["ui-game-profile", "save", KEYS[1]], Some(&json!({"info":{"name":"later"}})))?;
    assert_eq!(row(&h.check()?, "game_launch_profiles", KEYS[1])["generation"].as_i64(), generation.as_i64().map(|g| g + 1));
    Ok(())
}

#[test]
fn pending_receipt_cannot_reuse_consent_after_a_member_or_group_changes() -> Result {
    for replaced_group in [false, true] {
        let h = initialized()?;
        let path = db(&h);
        let index = Connection::open(h.metadata().join("index.sqlite3"))?;
        prepare_mixed_delete(&h, &path, &index)?;
        let report = h.check()?;
        h.ok(&["ui-metadata", "plan"], Some(&full(&report)))?;
        // 替换回执组和外部编辑业务行都使排队中的确认失效。
        if replaced_group {
            index.execute("UPDATE receipts SET id='replacement' WHERE id='pending-pair'", [])?;
        } else {
            let edited = "UPDATE game_launch_profiles SET profile='{\"info\":{\"name\":\"user-edit\"}}' WHERE game_id=?1";
            let affected = Connection::open(&path)?.execute(edited, [KEYS[1]])?;
            assert_eq!(affected, 1);
        }
        assert_ne!(h.check()?["reportId"], report["reportId"]);
        h.reject(&["ui-metadata", "apply"])?;
        assert_counts(&path, &index, (1, 2))?;
        let name = profile_name(&path, KEYS[1])?;
        assert_eq!(name, if replaced_group { KEYS[1] } else { "user-edit" });
        // 废弃确认不能回滚编辑，原待办仍由用户取消。
        assert_eq!(h.json(&["ui-metadata", "status"])?["pending"], true);
        h.ok(&["ui-metadata", "cancel"], None)?;
    }
    Ok(())
}

#[test]
fn identical_database_replacement_cannot_reuse_group_consent() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    prepare_mixed_delete(&h, &path, &index)?;
    let report = h.check()?;
    h.ok(&["ui-metadata", "plan"], Some(&full(&report)))?;
    let held = h.0.path().join("original.sqlite3");
    // 替代库保留同样的字节，但新文件身份必须独立校验。
    move_fixture(&path, &held)?;
    std::fs::copy(&held, &path)?;
    assert_ne!(h.check()?["reportId"], report["reportId"]);
    h.reject(&["ui-metadata", "apply"])?;
    assert_counts(&path, &index, (1, 2))?;
    Ok(())
}

#[test]
fn interrupted_group_publication_keeps_its_authorization_until_verified() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    prepare_mixed_delete(&h, &path, &index)?;
    let report = h.check()?;
    h.ok(&["ui-metadata", "plan"], Some(&full(&report)))?;
    // 模拟两条业务记录已到目标，但计划最后的 SQLite 事务被中断。
    index.execute_batch("CREATE TRIGGER interrupt_group BEFORE DELETE ON receipts BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
    h.reject(&["ui-metadata", "apply"])?;
    assert_counts(&path, &index, (2, 2))?;
    assert_eq!(h.json(&["ui-metadata", "status"])?["pending"], true);
    index.execute_batch("DROP TRIGGER interrupt_group")?;
    // 恢复时只结算原确认的发布，不重新分配那些已经核验的头代次。
    h.ok(&[], None)?;
    assert_counts(&path, &index, (2, 0))?;
    let finished = h.check()?;
    assert_eq!(finished["pending"], false);
    for key in KEYS {
        assert_eq!(row(&finished, "game_launch_profiles", key)["generation"], row(&report, "game_launch_profiles", key)["generation"]);
    }
    Ok(())
}

#[test]
fn keeping_an_unpublished_addition_does_not_create_a_trusted_deletion() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    prepare_mixed_delete(&h, &path, &index)?;
    // 将第二项还原到“已准备新增、业务尚未落地”，沿用真实写者生成的规范对象。
    index.execute("UPDATE receipts SET after=before,before=NULL WHERE kind='game_launch_profiles' AND key=?1", [KEYS[1]])?;
    index.execute("DELETE FROM heads WHERE kind='game_launch_profiles' AND key=?1", [KEYS[1]])?;
    Connection::open(&path)?.execute("DELETE FROM game_launch_profiles WHERE game_id=?1", [KEYS[1]])?;
    let report = h.check()?;
    assert_eq!(row(&report, "game_launch_profiles", KEYS[1])["actions"], json!(["keep"]));
    h.ok(&["ui-metadata", "plan"], Some(&full(&report)))?;
    h.ok(&["ui-metadata", "apply"], None)?;
    // 已准备但从未登记的业务行，不允许被合成为逻辑删除。
    assert_counts(&path, &index, (1, 0))?;
    let heads: i64 = index.query_row("SELECT count(*) FROM heads WHERE kind='game_launch_profiles' AND key=?1", [KEYS[1]], |r| r.get(0))?;
    assert_eq!(heads, 0, "保留已核实的未登记记录不能创造删除代次");
    Ok(())
}

#[test]
fn unavailable_group_cannot_be_resolved_through_another_member_or_rebuild() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    prepare_mixed_delete(&h, &path, &index)?;
    // 只移开本次测试的正常业务库；回执及其可信对象仍在原目录。
    let held = h.0.path().join("held-original.sqlite3");
    move_fixture(&path, &held)?;
    let report = h.check()?;
    for key in KEYS {
        let member = row(&report, "game_launch_profiles", key);
        assert_eq!(member["receiptState"], "unavailable");
        assert_eq!(member["actions"], json!([]));
    }
    // 整库重建也不能绕过在别处尚未读取的业务回执。
    assert!(report["rebuild"]["blocker"].is_string());
    assert!(!h.run(&["ui-metadata", "rebuild"], Some(&json!({"reportId":report["reportId"],"items":[]})))?.status.success());
    assert!(!path.exists());
    move_fixture(&held, &path)?;
    assert_counts(&path, &index, (1, 2))?;
    assert_eq!(row(&h.check()?, "game_launch_profiles", KEYS[1])["receiptState"], "conflict");
    Ok(())
}

#[test]
fn split_sqlite_commit_reports_waiting_without_overwriting_the_saved_profile() -> Result {
    for source_commits in [true, false] {
        let h = initialized()?;
        let path = db(&h);
        let live = Connection::open(&path)?;
        super::super::personal::register_game(&live, KEYS[0])?;
        h.ok(SAVE_FIRST, Some(&json!({"info":{"name":"A"}})))?;
        let index = Connection::open(h.metadata().join("index.sqlite3"))?;
        let head = || {
            index.query_row("SELECT current,generation FROM heads WHERE kind='game_launch_profiles' AND key=?1", [KEYS[0]], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
        };
        // 两种 SQLite 提交边界均以同一业务前态和可信世代作为对照。
        let before = head()?;
        fail_profile_save(&h, &index, (live, source_commits))?;
        let expected = if source_commits { "B" } else { "A" };
        assert_eq!(profile_name(&path, KEYS[0])?, expected);
        let report = h.check()?;
        let item = row(&report, "game_launch_profiles", KEYS[0]);
        // 失败的请求不可假称已结算；报表只提示等待正式核验。
        assert_eq!(item["receiptState"], "awaitingCheck");
        assert_eq!(item["actions"], json!([]));
        assert_eq!((head()?, pending_profiles(&index)?), (before.clone(), 1));
        h.ok(&[], None)?;
        // 结算是否推进版本取决于源提交是否实际发生，不取决于返回码。
        let settled = head()?;
        assert_eq!(settled.0 == before.0, !source_commits);
        assert_eq!(settled.1, before.1 + i64::from(source_commits));
        assert_eq!(pending_profiles(&index)?, 0);
        h.ok(&[], None)?;
        assert_eq!(head()?, settled);
        assert_eq!(profile_name(&path, KEYS[0])?, expected);
    }
    Ok(())
}

fn fail_profile_save(home: &Home, index: &Connection, (live, source_commits): (Connection, bool)) -> Result {
    if source_commits {
        // 只阻止恢复索引结算，业务库正常提交。
        index.execute_batch("CREATE TRIGGER reject_finish BEFORE DELETE ON receipts BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
    } else {
        // 延迟约束让 prepare 成功后才在源 COMMIT 失败；业务 UPDATE 本身并未报错。
        live.execute_batch(
            "CREATE TABLE fixture_parent(id INTEGER PRIMARY KEY);
             CREATE TABLE fixture_child(id REFERENCES fixture_parent(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER reject_commit AFTER UPDATE ON game_launch_profiles BEGIN INSERT INTO fixture_child VALUES(1); END",
        )?;
    }
    let failed = home.run(SAVE_FIRST, Some(&json!({"info":{"name":"B"}})))?;
    assert!(!failed.status.success());
    // 解除故障并关掉夹具连接，再由下一真正的助手读回原业务证据。
    if source_commits {
        index.execute_batch("DROP TRIGGER reject_finish")?;
    } else {
        live.execute_batch("DROP TRIGGER reject_commit; DROP TABLE fixture_child; DROP TABLE fixture_parent")?;
    }
    close_fixture(live)
}

fn profile_name(path: &Path, key: &str) -> rusqlite::Result<String> {
    let db = Connection::open(path)?;
    let sql = "SELECT json_extract(profile,'$.info.name') FROM game_launch_profiles WHERE game_id=?1";
    let name = db.query_row(sql, [key], |r| r.get(0))?;
    Ok(name)
}

#[test]
fn conflicting_business_row_preserves_record_head_objects_and_unfinished_receipt() -> Result {
    let h = initialized()?;
    let live = Connection::open(db(&h))?;
    let key = KEYS[0];
    let kind = "game_launch_profiles";
    super::super::personal::register_game(&live, key)?;
    let save = |name| h.run(&["ui-game-profile", "save", key], Some(&json!({"info":{"name":name}})));
    for name in ["older", "trusted"] {
        assert!(save(name)?.status.success());
    }
    // 用真实助手建立两代可信对象，比较它们是否被冲突现场覆盖。
    let versions = h.head_versions(kind, key)?;
    let objects = h.metadata().join("objects");
    let wanted = (versions.0.as_str(), versions.1.as_deref().unwrap());
    let copies = object_bytes(&objects, wanted)?;
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    index.execute_batch("CREATE TRIGGER stop_finish BEFORE DELETE ON receipts BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
    assert_eq!(save("intended")?.status.code(), Some(1));
    index.execute_batch("DROP TRIGGER stop_finish")?;
    let pending = receipt(&index, (kind, key))?;
    assert_eq!(pending.1, versions.0);
    assert_ne!(pending.2, versions.0);
    // 先证明计划目标确实已提交，再让其他写者改到一个不同的值。
    let profile = || live.query_row("SELECT profile FROM game_launch_profiles WHERE game_id=?", [key], |r| r.get::<_, String>(0));
    assert_eq!(serde_json::from_str::<Value>(&profile()?)?["info"]["name"], "intended");
    // 业务提交已成功、可信结算尚未成功，另一个工具又写入了语义不同的有效业务行。
    let third = r#"{ "info": { "name": "outside" } }"#;
    assert_eq!(live.execute("UPDATE game_launch_profiles SET profile=? WHERE game_id=?", (third, key))?, 1);
    // 两次真正启动都不得消费此回执、丢失对象或清空外部编辑。
    for _ in 0..2 {
        h.ok(&[], None)?;
        let report = h.check()?;
        let item = row(&report, kind, key);
        assert_eq!(item["receiptState"], "conflict");
        assert_eq!(report["pending"], false, "未决业务回执不是已授权恢复计划");
        assert_eq!(profile()?, third);
        assert_eq!(h.head_versions(kind, key)?, versions);
        assert_eq!(object_bytes(&objects, wanted)?, copies);
        assert_eq!(receipt(&index, (kind, key))?, pending);
    }
    Ok(())
}

fn object_bytes(objects: &Path, (current, previous): (&str, &str)) -> Result<(Vec<u8>, Vec<u8>)> {
    Ok((read_fixture(objects.join(current))?, read_fixture(objects.join(previous))?))
}

fn receipt(index: &Connection, (kind, key): (&str, &str)) -> rusqlite::Result<(String, String, String)> {
    index.query_row("SELECT id,before,after FROM receipts WHERE kind=? AND key=?", (kind, key), |r| r.try_into())
}
