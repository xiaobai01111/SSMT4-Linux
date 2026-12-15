//! 派生缓存可再生，但不得替代可信位置、受保护计划或失联现场。
use super::*;

const REPAIR: &[&str] = &["ui-metadata", "safe-repair"];
// 排除 check 结果和报告这些可修复投影，只对业务信任边界做前后比较。
const HEADS: &str = "SELECT kind,key,format,current,previous,generation FROM heads ORDER BY kind,key";
const STATE: &str = "SELECT name,value FROM state WHERE name!='report' ORDER BY name";

type SqlRows = Vec<Vec<rusqlite::types::Value>>;

fn authority(db: &Connection) -> rusqlite::Result<(SqlRows, SqlRows)> {
    fn rows(db: &Connection, query: &str) -> rusqlite::Result<SqlRows> {
        let mut stmt = db.prepare(query)?;
        let count = stmt.column_count();
        let entries = stmt.query_map([], |row| (0..count).map(|i| row.get(i)).collect())?;
        entries.collect()
    }
    Ok((rows(db, HEADS)?, rows(db, STATE)?))
}

fn edited_home() -> Result<(Home, PathBuf, PathBuf, String)> {
    let h = Home::new()?;
    h.bind_roots()?;
    // 先建立可信配置，再模拟外部编辑与无法归类的删除。
    let games = h.root().join("config/games");
    fs::create_dir_all(&games)?;
    let original = games.join("removed.conf");
    write_fixture(&original, "version=2\ngame_id=removed\nquality=high\n")?;
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "home-games", "select", "first"])?;
    h.check()?;
    let live = fs::read_to_string(h.conf())?;
    let edited = super::replace_first_game(&live, "external");
    assert_ne!(edited, live);
    write_fixture(h.conf(), &edited)?;
    let held = h.0.path().join("removed.conf");
    move_fixture(&original, &held)?;
    Ok((h, original, held, edited))
}

#[test]
fn safe_repair_regenerates_only_results_and_retains_edit_and_unknown_removal() -> Result {
    let (h, original, held, edited) = edited_home()?;
    let db = Connection::open_with_flags(h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let cached = || db.query_row("SELECT value FROM state WHERE name='report'", [], |row| row.get::<_, String>(0));
    let result = |kind: &str| db.query_row("SELECT result FROM heads WHERE kind=?1", [kind], |row| row.get::<_, String>(0));
    let trusted = authority(&db)?;
    // 损坏缓存和结果列，不能损坏修复所依赖的可信头。
    db.execute("UPDATE state SET value='{' WHERE name='report'", [])?;
    db.execute("UPDATE heads SET result=X'00' WHERE kind='layout' AND key='active'", [])?;
    let repaired = h.json(REPAIR)?;
    assert_eq!(repaired["outcome"], "repaired");
    assert_eq!(repaired["reportRebuilt"], true);
    assert_eq!(result("layout")?, "consistent", "健康可信头旁的坏缓存可重建");
    assert_eq!(result("config-home-games")?, "changed");
    assert_eq!(result("config-game")?, "missing");
    let report = &repaired["report"];
    // 可用的新报告还需明确标记变化和缺失；修复不是接受现场。
    assert_eq!(home_games(report)["state"], "changed");
    let all = report["items"].as_array().context("缺少回读项目")?;
    assert!(all.iter().any(|i| i["kind"] == "config-game" && i["key"] == "removed" && i["source"] == "trusted" && i["state"] == "missing"));
    assert_eq!(serde_json::from_str::<Value>(&cached()?)?["items"], report["items"]);
    assert_eq!(read_fixture(h.conf())?, edited.as_bytes());
    assert!(!original.exists());
    assert_eq!(read_fixture(&held)?, b"version=2\ngame_id=removed\nquality=high\n");
    assert_eq!(authority(&db)?, trusted);
    let steps: i64 = db.query_row("SELECT count(*) FROM steps", [], |row| row.get(0))?;
    assert_eq!(steps, 0);
    assert_eq!(report["pending"], false);

    let saved = cached()?;
    // 无变化重复执行须返回同一派生结果，不开启任何恢复动作。
    assert_eq!(h.json(REPAIR)?["outcome"], "noChange");
    assert_eq!(cached()?, saved);
    // 单独重算结果列不得顺便重建完整报告。
    db.execute("UPDATE heads SET result='' WHERE kind='layout'", [])?;
    let result_only = h.json(REPAIR)?;
    assert_eq!(result_only["outcome"], "repaired");
    assert_eq!(result_only["reportRebuilt"], false);
    assert_eq!(result_only["headResults"], 1);
    assert_eq!(result("layout")?, "consistent");
    // 缺失和格式不完整的报告都从同一组证据重建。
    db.execute("DELETE FROM state WHERE name='report'", [])?;
    assert_eq!(h.json(REPAIR)?["reportRebuilt"], true);
    assert_eq!(cached()?, saved);
    db.execute("UPDATE state SET value='{}' WHERE name='report'", [])?;
    assert_eq!(h.json(REPAIR)?["reportRebuilt"], true);
    assert_eq!(cached()?, saved);

    // 遇到较新的未知格式，健康其他项仍能核对，陌生项不能修补。
    db.execute("UPDATE heads SET format=2,result='obsolete' WHERE kind='config-game' AND key='removed'", [])?;
    let partial = h.json(REPAIR)?;
    assert!(partial["unverifiedHeadResults"].as_u64().unwrap() > 0);
    assert_eq!(result("config-game")?, "obsolete", "无法校验的可信头不能修补检查状态");
    db.execute("UPDATE heads SET format=1 WHERE kind='config-game' AND key='removed'", [])?;
    assert_eq!(h.json(REPAIR)?["outcome"], "repaired");

    h.choose_item(report, home_games(report), "restore")?;
    let queued = h.json(&["ui-metadata", "status"])?["planProgress"].clone();
    // 活动计划持有自己的报告和阶段；安全修复不得覆盖这份确认。
    db.execute("UPDATE state SET value='{' WHERE name='report'", [])?;
    db.execute("UPDATE heads SET result='obsolete' WHERE kind='layout'", [])?;
    assert_eq!(h.json(REPAIR)?["outcome"], "pending");
    assert_eq!(cached()?, "{");
    assert_eq!(result("layout")?, "obsolete");
    db.execute("UPDATE state SET value=? WHERE name='report'", [&saved])?;
    assert_eq!(h.json(&["ui-metadata", "status"])?["planProgress"], queued);
    h.json(&["ui-metadata", "cancel"])?;

    // 含受保护引导项的报告即使面临派生错误也必须原样保留。
    db.execute("UPDATE state SET value=json_insert(value,'$.items[#]',json('{\"kind\":\"bootstrap\"}')) WHERE name='report'", [])?;
    let protected = cached()?;
    assert_eq!(h.json(REPAIR)?["outcome"], "protected");
    assert_eq!(cached()?, protected);
    assert_eq!(result("layout")?, "obsolete");
    assert_eq!(read_fixture(h.conf())?, edited.as_bytes());
    assert!(!original.exists());
    Ok(())
}

#[test]
fn safe_repair_cannot_establish_a_missing_recovery_store() -> Result {
    // 未建立可信根时不创建只有派生内容的恢复库。
    let h = Home::new()?;
    let unavailable = h.json(REPAIR)?;
    assert_eq!(unavailable["outcome"], "unavailable");
    assert_eq!(unavailable["report"]["items"][0]["actions"], json!([]));
    assert!(!h.metadata().exists());
    h.reject(&["ui-metadata", "safe-repair", "extra"])
}
