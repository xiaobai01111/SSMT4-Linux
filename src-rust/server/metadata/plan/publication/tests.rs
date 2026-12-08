//! 在临时配置卷上重现两个 SQLite 连接的提交顺序。
use super::*;
use crate::server::{config::DATABASE_FILE, database::Database};
use serde_json::json;

const PROFILE: &str = "game_launch_profiles";
const KEY: &str = "selected";

fn report_for_profile(snapshot: Snapshot, trusted: Option<String>) -> io::Result<Report> {
    // 只补齐固定索引的字段；活动值必须来自真实业务投影。
    let current = snapshot.items.iter().find(|item| item.kind == PROFILE && item.key == KEY);
    let actual = receipts::fingerprint(current.map(|item| &item.value))?;
    let row = Row {
        id: scan::id(PROFILE, KEY, "trusted"),
        kind: PROFILE.into(),
        key: KEY.into(),
        state: "changed".into(),
        fields: Vec::new(),
        needs_configuration: Vec::new(),
        generation: 1,
        actions: vec!["restore"],
        reason: None,
        source: "trusted",
        receipt_group: None,
        receipt_database: None,
        receipt_state: None,
        actual,
        trusted,
        witness: None,
        latest_fault: None,
        // 本例制造的是现场并发变更，而不是可信备份文件损坏。
        damaged: false,
        game_evidence: None,
    };
    Ok(Report { id: String::new(), rows: vec![row], snapshot, rebuild: None, browser_profile_rebuild: None })
}

fn update_profile(db: &Connection, name: &str) -> io::Result<()> {
    // 相同稳定键有三个不同的合法值，不能只靠存在性抓住第三态。
    let profile = json!({"info": {"name": name}});
    let inserted = db.execute("INSERT OR REPLACE INTO game_launch_profiles VALUES(?1,?2)", (KEY, profile.to_string())).map_err(sql)?;
    assert_eq!(inserted, 1);
    Ok(())
}

#[test]
fn database_writer_recognizes_its_commit_but_rejects_an_externally_written_target() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let directory = std::fs::File::open(root)?;
    let path = root.join(DATABASE_FILE);
    // 使用正式迁移初始化，锁内回读也要经过真实结构校验。
    Database::open_at(&path).and_then(Database::shutdown).map_err(io::Error::other)?;
    let outside = Connection::open(&path).map_err(sql)?;
    outside.busy_timeout(std::time::Duration::ZERO).map_err(sql)?;
    update_profile(&outside, "用户确认的值")?;
    let value = json!({"formatVersion":1, "profile": {"info": {"name": "目标值"}}});
    let target = receipts::fingerprint(Some(&value))?;
    let mut snapshot = Snapshot::default();
    business_db::capture((root, root), &directory, &mut snapshot)?;
    let report = report_for_profile(snapshot, target.clone())?;
    // 两端必须真正不同，确保预检会产生要写入的项目。
    let [row] = report.rows.as_slice() else { unreachable!() };
    let token = uuid::Uuid::new_v4().simple().to_string();
    let mut before = Source::from(row);
    before.bind_database(&report.snapshot, row, Some(&token));
    let step = Step {
        id: row.id.clone(),
        item: Item { kind: PROFILE.into(), key: KEY.into(), value },
        accept: false,
        before,
        target: target.clone(),
        done: false,
    };
    let batch = [step];
    assert_eq!(selected_database(&batch, &report, None)?.len(), 1);

    // 外部连接在重验时必须立即争锁失败，不能让第二次读取退回到预检阶段。
    let check = |resume: bool| {
        business_db::stage((root, root, &directory), (false, Some(&token)), |snapshot| {
            let lock = outside.execute_batch("BEGIN IMMEDIATE").expect_err("回读必须持有写锁");
            assert_eq!(lock.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy));
            let fresh = report_for_profile(snapshot, target.clone())?;
            let items = selected_database(&batch, &fresh, resume.then_some(root))?;
            Ok((items, fresh.snapshot))
        })
    };
    let rejected = |resume| {
        let error = check(resume).err().expect("计划前态不匹配");
        assert_eq!(error.to_string(), stale().to_string());
    };
    // 外部变更在预检之后提交；无论是否续作，都不能覆盖这个值。
    update_profile(&outside, "预检后的第三值")?;
    rejected(false);
    rejected(true);
    let current: String =
        outside.query_row("SELECT profile FROM game_launch_profiles WHERE game_id=?1", [KEY], |r| r.get(0)).map_err(sql)?;
    assert_eq!(serde_json::from_str::<serde_json::Value>(&current)?["info"]["name"], "预检后的第三值");

    // Exact target equality after someone else's SQLite commit is not this plan's proof.
    update_profile(&outside, "目标值")?;
    rejected(false);
    rejected(true);

    // Retry from the original pre-state, then recognize both the committed key and the durable proof.
    update_profile(&outside, "用户确认的值")?;
    let (stage, _) = check(true)?.expect("原前态允许继续发布");
    assert!(stage.publish(|_, _| unreachable!("合并不能替换主库"))?.is_none());
    assert!(check(true)?.is_none());
    // Even if somebody restores the exact original pre-state, do not replay a committed plan.
    update_profile(&outside, "用户确认的值")?;
    rejected(true);
    Ok(())
}
