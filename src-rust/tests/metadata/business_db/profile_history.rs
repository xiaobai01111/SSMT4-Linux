//! 旧版本只能由原游戏的受保护来源授权，现场凭据和未选游戏均不属于历史覆盖范围。
use super::{APPLY, Fixture, KEY, KIND, OTHER, SECRET, STATUS, external, item, profile, read_profile};
use crate::{Result, business_db::preserved_original, legacy_object, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs;

fn unregister_game(f: &Fixture) -> Result {
    // 配置行保留，单独删除游戏授权来源，不能把两种缺失混在一起。
    let removed = Connection::open(&f.path)?.execute("DELETE FROM game_resources WHERE id=?", [KEY]).context("模拟所选游戏注销")?;
    assert_eq!(removed, 1);
    Ok(())
}

#[test]
fn previous_profile_restore_keeps_secrets_unselected_rows_and_verified_original() -> Result {
    let f = Fixture::with_damaged_current()?;
    f.queue("previous")?;
    assert_eq!(f.home.json(&["ui-metadata", "cancel"])?["pending"], false);
    // 取消应只弃掉计划，而不是改写现场或将头退回历史。
    assert_eq!(read_profile(&f.path, KEY)?, profile("outside", SECRET));
    assert_eq!(f.saved_head()?, f.latest);
    f.queue("previous")?;
    // 在重新同意后改未选游戏，验证与所选行分开授权且不回滚其改动。
    external(&f.path, OTHER, &profile("edited after consent", "other-secret"))?;
    f.pause_after_business_publish()?;
    let expected = profile("earlier", SECRET);
    assert_eq!(read_profile(&f.path, KEY)?, expected);
    assert_eq!(f.saved_head()?, f.latest);
    let original = preserved_original(&f.path)?;
    // 备份是发布前实际整库，不是头里的投影；两行都应保留各自当时的值。
    assert_eq!(read_profile(&original, KEY)?, profile("outside", SECRET));
    assert_eq!(read_profile(&original, OTHER)?, profile("edited after consent", "other-secret"));
    f.interrupt(false)?;
    // 解除故障后只继续现有计划，不生成新事务或选择另一代内容。
    let r = f.home.json(APPLY)?;
    assert_eq!(r["pending"], false);
    assert_eq!(r["planProgress"]["phase"], "settled");
    assert_eq!(f.home.json(&["ui-game-profile", "read", KEY])?, expected);
    assert_eq!(f.saved_head()?, f.old);
    assert_eq!(read_fixture(f.object(&f.latest))?, b"damaged current fixture");
    assert_eq!(read_profile(&f.path, OTHER)?, profile("edited after consent", "other-secret"));
    assert_eq!(f.home.json(APPLY)?["planProgress"], r["planProgress"]);
    Ok(())
}

#[test]
fn changed_selected_row_catalog_or_recovery_point_never_uses_prior_consent() -> Result {
    for change in ["public", "private", "catalog", "old-replaced", "latest-repaired", "after-commit", "after-revert"] {
        assert_changed_confirmation_is_rejected(change)?;
    }
    Ok(())
}

fn assert_changed_confirmation_is_rejected(change: &str) -> Result {
    let f = Fixture::new()?;
    // 某一例用真正的旧字节修复最新头，检验历史资格随完整性恢复而失效。
    let original = read_fixture(f.object(&f.latest))?;
    f.damage()?;
    f.queue("previous")?;
    if matches!(change, "after-commit" | "after-revert") {
        f.pause_after_business_publish()?;
        f.interrupt(false)?;
    }
    change_confirmation_evidence(&f, change, original)?;
    let before = read_profile(&f.path, KEY)?;
    f.home.reject(APPLY)?;
    assert_eq!(f.home.json(STATUS)?["pending"], true);
    assert_eq!(read_profile(&f.path, KEY)?, before, "{change}");
    assert_eq!(f.saved_head()?, f.latest);
    Ok(())
}

fn change_confirmation_evidence(f: &Fixture, change: &str, original: Vec<u8>) -> Result {
    // 区分仅变更公共字段、仅轮换私有字段和已发布后回到原值三种业务写者。
    let (name, secret) = match change {
        "public" | "after-commit" => ("new decision", SECRET),
        "after-revert" => ("outside", SECRET),
        "private" => ("outside", "rotated-fixture"),
        "catalog" => return unregister_game(f),
        "old-replaced" => {
            // 外来 inode 使用原内容，单凭散列相等不能继续历史恢复。
            let path = f.object(&f.old);
            let held = f.home.0.path().join("old-object");
            move_fixture(&path, &held)?;
            fs::copy(held, path)?;
            return Ok(());
        }
        _ => return write_fixture(f.object(&f.latest), original),
    };
    external(&f.path, KEY, &profile(name, secret))
}

fn replace_previous(f: &Fixture, index: &Connection, case: &str) -> Result {
    // 形成可校验的坏内容对象，区分结构/授权问题与单纯摘要损坏。
    let bytes = read_fixture(f.object(&f.old))?;
    let mut archived: Value = serde_json::from_slice(&bytes)?;
    match case {
        "bad-body" => archived["profile"] = json!("not a profile"),
        "private-body" => archived["profile"] = profile("private", "forbidden-archived-secret"),
        "foreign-key" => archived["gameId"] = json!(OTHER),
        _ => archived.as_object_mut().context("缺少旧档案")?.retain(|key, _| key != "gameId"),
    }
    let digest = legacy_object(&f.home, index, &archived)?;
    index.execute("UPDATE heads SET previous=? WHERE kind=? AND key=?", (&digest, KIND, KEY)).context("绑定测试的不可用历史对象")?;
    Ok(())
}

fn disqualify_history(f: &Fixture, index: &Connection, case: &str) -> Result {
    match case {
        "both-bad" => write_fixture(f.object(&f.old), b"bad earlier fixture"),
        "bad-body" | "private-body" | "foreign-key" | "unbound" => replace_previous(f, index, case),
        "tombstone" => {
            // 已确认删除不能被当成一个损坏的头。
            index.execute("UPDATE heads SET current=NULL WHERE kind=? AND key=?", (KIND, KEY)).context("标记当前配置已删除")?;
            Ok(())
        }
        "unsettled" => {
            // 尚待结算的业务写入优先于历史方向。
            let sql = "INSERT INTO receipts VALUES('pending',?,?,?,?)";
            let pending = index.execute(sql, (KIND, KEY, &f.old, &f.latest));
            pending.context("登记阻止历史恢复的未决回执")?;
            Ok(())
        }
        _ => unregister_game(f),
    }
}

#[test]
fn damaged_untrusted_or_deleted_profile_never_receives_a_historical_restore_direction() -> Result {
    for case in ["both-bad", "bad-body", "private-body", "foreign-key", "unbound", "tombstone", "unsettled", "unregistered-game"] {
        let f = Fixture::new()?;
        // 正常头不应先展示历史方向，坏头也只在全部条件满足时才展示。
        assert!(item(&f.home.check()?, "previous").is_none());
        f.damage()?;
        let index = Connection::open_with_flags(f.home.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        disqualify_history(&f, &index, case)?;
        let r = f.home.check()?;
        assert!(item(&r, "previous").is_none_or(|i| i["actions"] == json!([])), "{case}");
        assert_eq!(r["pending"], false);
        assert_eq!(read_profile(&f.path, KEY)?, profile("outside", SECRET));
        assert!(!r.to_string().contains("forbidden-archived-secret"));
    }
    Ok(())
}

#[test]
fn unbound_legacy_current_remains_readable_and_normal_saves_create_bound_versions() -> Result {
    let f = Fixture::new()?;
    let index = Connection::open_with_flags(f.home.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let mut archived: Value = serde_json::from_slice(&read_fixture(f.object(&f.latest))?)?;
    // 旧格式没有游戏绑定字段；确保它原来绑定的是本场景的游戏。
    let formerly_bound = archived.as_object_mut().context("不是配置对象")?.remove("gameId");
    assert_eq!(formerly_bound, Some(json!(KEY)));
    archived["formatVersion"] = json!(1);
    let legacy = legacy_object(&f.home, &index, &archived)?;
    index.execute("UPDATE heads SET current=? WHERE kind=? AND key=?", (&legacy, KIND, KEY)).context("启用测试的旧格式可信头")?;
    external(&f.path, KEY, &profile("latest", SECRET))?;
    let report = f.home.check()?;
    assert_eq!(item(&report, "trusted").context("升级后缺少当前记录")?["state"], "consistent");
    assert_eq!(f.saved_head()?, legacy);
    // 与恢复前同一私有字段必须来自现场；不能为升级自动重写旧头。
    external(&f.path, KEY, &profile("outside", SECRET))?;
    f.queue("trusted")?;
    f.home.json(APPLY)?;
    assert_eq!(read_profile(&f.path, KEY)?, profile("latest", SECRET));
    // 正常保存才迁移到带游戏绑定的格式，而且仍不归档私有字段。
    f.home.ok(&["ui-game-profile", "save", KEY], Some(&json!({"info":{"name":"after upgrade"}})))?;
    let current = f.saved_head()?;
    assert_ne!(current, legacy);
    let bound: Value = serde_json::from_slice(&read_fixture(f.object(&current))?)?;
    assert_eq!(bound["gameId"], KEY);
    assert!(!bound.to_string().contains(SECRET));
    Ok(())
}

#[test]
fn already_matching_profile_requires_explicit_history_choice_and_a_fresh_commit() -> Result {
    let f = Fixture::with_damaged_current()?;
    // 现场已经匹配内容，但没有用户确认或新业务事务就不能推进头。
    external(&f.path, KEY, &profile("earlier", SECRET))?;
    assert_eq!(f.saved_head()?, f.latest);
    f.queue("previous")?;
    let r = f.home.json(APPLY)?;
    assert_eq!(r["planProgress"]["phase"], "settled");
    assert_eq!(f.saved_head()?, f.old);
    assert_commit_proof(&f, &r)?;
    assert_eq!(read_profile(&f.path, KEY)?, profile("earlier", SECRET));
    Ok(())
}

fn assert_commit_proof(f: &Fixture, report: &Value) -> Result {
    // 真实提交凭据可在业务库验证，但不得暴露给报告消费者。
    let db = Connection::open_with_flags(&f.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let token: String = db.query_row("SELECT token FROM metadata_recovery_commit", [], |r| r.get(0))?;
    assert!(!token.is_empty() && !report.to_string().contains(&token));
    Ok(())
}

#[test]
fn missing_profile_row_is_not_an_authorization_to_recreate_it_from_history() -> Result {
    let f = Fixture::with_damaged_current()?;
    let db = Connection::open_with_flags(&f.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // 模拟只删除配置行而不注销游戏，仍不能用历史内容擅自补写。
    assert_eq!(db.execute("DELETE FROM game_launch_profiles WHERE game_id=?", [KEY])?, 1);
    assert_profile_still_missing(&f, &db)?;
    assert_eq!(f.saved_head()?, f.latest);
    Ok(())
}

// 对同一活动库连接再次查询，验证只读报告没有从历史补回已删业务行。
fn assert_profile_still_missing(f: &Fixture, db: &Connection) -> Result {
    assert!(item(&f.home.check()?, "previous").is_none());
    assert_eq!(db.query_row("SELECT count(*) FROM game_launch_profiles WHERE game_id=?", [KEY], |r| r.get::<_, i64>(0))?, 0);
    Ok(())
}
