//! 发布资源与结算可信头是不同阶段；重启须核对真实发布记录而非仅比较目标字节。
use super::{FIRST, Fixture, PROGRAM, PROGRAM_KEY, Result, TREE, check, ordinary_session, read_fixture, row, write_fixture};
use anyhow::Context;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::MetadataExt};

const OUTSIDE: &[u8] = b"version = '2.0.0'\nsources = []\n";

fn queue_restore(f: &Fixture, key: (&str, &str)) -> Result {
    // 用活动资源对应的可信条目 ID 提交，不把磁盘路径当作恢复授权。
    let report = check(f)?;
    let id = &row(&report, key)["id"];
    f.json(&["ui-metadata", "plan"], Some(&json!({"reportId":report["reportId"],"items":[{"id":id,"action":"restore"}]})))?;
    Ok(())
}

// 恢复发布可能重新格式化 TOML；只有原件保全要求字节完全相同。
fn table(bytes: &[u8]) -> Result<toml::Table> {
    let text = std::str::from_utf8(bytes).context("资源夹具不是 UTF-8")?;
    let decoded = text.parse().context("资源夹具不是有效 TOML")?;
    Ok(decoded)
}

#[test]
fn resource_head_changes_cannot_settle_an_earlier_confirmation() -> Result {
    for (key, file, late) in [
        (PROGRAM_KEY, PROGRAM, false),
        (PROGRAM_KEY, PROGRAM, true),
        (TREE, "resource/sources.toml", false),
        (FIRST, "Game/alpha/sources.toml", false),
    ] {
        assert_head_change_rejected(key, file, late)?;
    }
    Ok(())
}

// 不同资源的计划使用同一协议；逐次重建 HOME，防止上一轮待办影响另一资源。
fn assert_head_change_rejected(key: (&str, &str), file: &str, late: bool) -> Result {
    let f = Fixture::new()?;
    let session = f.session()?;
    f.json(&["ui-version", "edit"], None)?;
    ordinary_session(&f, session)?;
    let path = f.resources().join(file);
    let original = read_fixture(&path)?;
    write_fixture(&path, OUTSIDE)?;
    queue_restore(&f, key)?;
    let index = Connection::open(f.home.metadata().join("index.sqlite3"))?;
    // 前一例模拟较新格式；后一例在该项已回读、整批尚未提交时推进同一资源代次。
    if late {
        index.execute_batch(
            "CREATE TRIGGER new_generation AFTER UPDATE OF done ON steps WHEN NEW.done=1 BEGIN
            UPDATE heads SET generation=generation+1 WHERE kind=NEW.kind AND key=NEW.key; END",
        )?;
    } else {
        let updated = index.execute("UPDATE heads SET format=2 WHERE kind=? AND key=?", key).context("模拟资源头的后续格式")?;
        assert_eq!(updated, 1);
    }
    // 已变更的头不能被成功退出或其他早期故障掩盖，须返回明确的过期原因。
    let result = f.home.run(&["ui-metadata", "apply"], None)?;
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("报告已过期"), "{result:?}");
    let (steps, done): (i64, i64) = index.query_row("SELECT count(*),sum(done) FROM steps", [], |r| r.try_into())?;
    assert_eq!((steps, done), (1, i64::from(late)));
    let published = read_fixture(&path)?;
    if late {
        // 已回读的内容按 TOML 语义比较，过期拒绝不能撤销此前已验证的发布。
        assert_eq!(table(&published)?, table(&original)?);
    } else {
        assert_eq!(published, OUTSIDE, "过期格式不得改写现场");
    }
    let at: i64 = index.query_row("SELECT count(*) FROM state WHERE name='settledPlan'", [], |r| r.get(0))?;
    assert_eq!(at, 0, "不能签发已结算回执");
    Ok(())
}

#[test]
fn resource_settlement_after_restart_requires_the_registered_publication() -> Result {
    let f = Fixture::new()?;
    let session = f.session()?;
    f.json(&["ui-version", "edit"], None)?;
    ordinary_session(&f, session)?;
    let path = f.resources().join(PROGRAM);
    let original = read_fixture(&path)?;
    write_fixture(&path, OUTSIDE)?;
    queue_restore(&f, PROGRAM_KEY)?;

    let index = Connection::open(f.home.metadata().join("index.sqlite3"))?;
    // 保留真正登记的原件和候选，只在登记读回进度时打断首次应用。
    index.execute_batch(
        "CREATE TRIGGER fail_readback BEFORE UPDATE OF done ON steps WHEN NEW.done=1 BEGIN
        SELECT RAISE(ABORT, 'fixture interrupted progress'); END",
    )?;
    let interrupted = f.home.run(&["ui-metadata", "apply"], None)?;
    assert!(!interrupted.status.success(), "{interrupted:?}");
    assert!(String::from_utf8_lossy(&interrupted.stderr).contains("fixture interrupted progress"), "{interrupted:?}");
    index.execute_batch("DROP TRIGGER fail_readback")?;
    let source: String = index.query_row("SELECT source FROM steps WHERE done=0", [], |row| row.get(0))?;
    let source_value: Value = serde_json::from_str(&source)?;
    // 从生产日志取得备份路径，不猜测临时名称或枚举同名目录。
    let archive = source_value["resource_stage"]["archive"].as_str().context("缺少实际登记的资源归档")?;
    let backup = f.resources().join(archive).join("before-0");
    let published = read_fixture(&path)?;
    assert_eq!(table(&published)?, table(&original)?);
    // 仅比较目标内容不足以证明没有改写已经发布的 inode。
    let identity = fs::metadata(&path)?.ino();
    assert_eq!(read_fixture(&backup)?, OUTSIDE);
    // 两种篡改只影响凭据，不改写任何活动文件，让拒绝只取决于发布见证。
    let mut missing = source_value.clone();
    let source_fields = missing.as_object_mut().context("资源步骤源应为对象")?;
    source_fields.retain(|field, _| field != "resource_stage");
    let mut mismatch = source_value;
    mismatch["resource_stage"]["record"] = json!("unissued-record");
    let settlements = || index.query_row("SELECT count(*) FROM state WHERE name='settledPlan'", [], |row| row.get::<_, i64>(0));
    // 缺失记录与伪造记录都必须留下原发布状态，并保留那个未完成的真实步骤。
    for synthetic in [missing, mismatch] {
        let encoded = serde_json::to_string(&synthetic)?;
        index.execute("UPDATE steps SET source=?1", [&encoded])?;
        let rejected = f.home.run(&["ui-metadata", "apply"], None)?;
        assert!(!rejected.status.success(), "{rejected:?}");
        let saved: String = index.query_row("SELECT source FROM steps WHERE done=0", [], |row| row.get(0))?;
        assert_eq!(saved, encoded);
        assert_eq!(settlements()?, 0);
        assert_eq!(read_fixture(&backup)?, OUTSIDE);
        assert_eq!(read_fixture(&path)?, published);
        assert_eq!(fs::metadata(&path)?.ino(), identity);
    }

    // 恢复原登记后重开助手，只结算这次发布，不替换活动文件或保留的原件。
    index.execute("UPDATE steps SET source=?1", [&source])?;
    f.home.ok(&["ui-metadata", "apply"], None)?;
    assert_eq!(settlements()?, 1);
    assert_eq!(index.query_row("SELECT count(*) FROM steps", [], |row| row.get::<_, i64>(0))?, 0);
    assert_eq!(fs::metadata(&path)?.ino(), identity);
    assert_eq!(read_fixture(&backup)?, OUTSIDE);
    Ok(())
}
