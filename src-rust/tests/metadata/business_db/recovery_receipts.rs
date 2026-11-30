//! 通过离线助手验证人工计划与未决业务回执的边界。
use super::{Home, Result, close_fixture, db, initialized, row};
use rusqlite::Connection;
use serde_json::json;
use std::path::Path;

const KEYS: [&str; 2] = ["first", "second"];

fn prepare_interrupted_delete(h: &Home, live: Connection, index: &Connection) -> Result {
    // 用真实写者产生两个可信头，不直接制造无法回读的测试摘要。
    for key in KEYS {
        let registered = live.execute("INSERT INTO game_resources VALUES(?1,?1,?1,'1','','','','[]','','','')", [key])?;
        assert_eq!(registered, 1);
        h.ok(&["ui-game-profile", "save", key], Some(&json!({"info":{"name":key}})))?;
    }
    // 两个对象组成同一次未决删除：业务数据已经提交，索引还没有确认。
    let pending = index.execute(
        "INSERT INTO receipts(id,kind,key,before,after)
         SELECT 'pending-pair',kind,key,current,NULL FROM heads
         WHERE kind='game_launch_profiles' AND key IN (?1,?2)",
        KEYS,
    )?;
    assert_eq!(pending, 2);
    let deleted = live.execute("DELETE FROM game_launch_profiles WHERE game_id IN (?1,?2)", KEYS)?;
    assert_eq!(deleted, 2);
    // 助手必须从已关闭、已经提交的另一个连接独立观察现场。
    close_fixture(live)?;
    Ok(())
}

fn assert_counts(path: &Path, index: &Connection, expected: (i64, i64)) -> Result {
    // 同时检查业务卷与索引；只看拒绝的退出码抓不到部分发布。
    let physical = Connection::open(path)?;
    let profiles: i64 = physical.query_row("SELECT count(*) FROM game_launch_profiles WHERE game_id IN (?1,?2)", KEYS, |r| r.get(0))?;
    let receipts: i64 = index.query_row("SELECT count(*) FROM receipts WHERE id='pending-pair'", [], |r| r.get(0))?;
    assert_eq!((profiles, receipts), expected);
    Ok(())
}

#[test]
fn recovery_must_select_the_whole_pending_receipt_before_publishing() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let live = Connection::open(&path)?;
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    prepare_interrupted_delete(&h, live, &index)?;

    let report = h.check()?;
    h.choose_item(&report, row(&report, "game_launch_profiles", KEYS[0]), "restore")?;
    h.reject(&["ui-metadata", "apply"])?;
    assert_counts(&path, &index, (0, 2))?;
    // 拒绝必须发生在记录发布进度前，否则用户将失去撤销和补齐选择的机会。
    h.ok(&["ui-metadata", "cancel"], None)?;

    let report = h.check()?;
    let items = KEYS.map(|key| json!({"id":row(&report, "game_launch_profiles", key)["id"], "action":"restore"}));
    h.ok(&["ui-metadata", "plan"], Some(&json!({"reportId":report["reportId"],"items":items})))?;
    h.ok(&["ui-metadata", "apply"], None)?;
    // 两条现场值已还原；同组凭据只能一起从索引移除。
    assert_counts(&path, &index, (2, 0))?;
    Ok(())
}
