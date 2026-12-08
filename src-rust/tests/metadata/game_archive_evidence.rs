//! 通过真实的恢复库副本与活动原件验证维修、拒绝和中断续作。
use super::{GAME, GameEvidence, Home, JOB, Result, damage_object, db, fixture_plan, game, hash, read_fixture, row, write_fixture};
use anyhow::Context;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[test]
fn repairs_only_the_corrupt_and_missing_recovery_copies() -> Result {
    let h = Home::new()?;
    let GameEvidence { root, integrity } = game(&h, false)?;
    let key = format!("{GAME}/{JOB}");
    let head = h.head_versions("installed-game", &key)?;
    let (_, plan) = fixture_plan(&root, false)?;
    // 两个独立子件同时损坏，维修不能只解决可见的第一项。
    let missing = h.metadata().join("objects").join(hash(&plan));
    fs::remove_file(&missing)?;
    let object = damage_object(&h, &hash(&integrity), b"broken")?;
    let original_inode = fs::metadata(&object)?.ino();
    // 维修只准写恢复库，活动登记连 SQLite 原始字节也必须保持。
    let business_db = read_fixture(db(&h))?;
    // 检查会发现损坏但不改写文件；只有显式维修命令可交换原件。
    let report = h.check()?;
    let item = row(&report, "installed-game", &key);
    assert_eq!(item["state"], "unavailable");
    assert_eq!(item["repairableGameEvidence"], true);
    assert_eq!(item["actions"], json!([]));
    assert!(report["gameEvidenceBindings"].is_null());
    assert_eq!(read_fixture(&object)?, b"broken");
    // 内部绑定不得随公开报告返回，也不能用于另一个游戏键。
    let report_id = report["reportId"].as_str().context("缺少维修报告标识")?;
    h.reject(&["ui-metadata", "repair-game-evidence", "other/7", report_id])?;
    let refreshed = h.json(&["ui-metadata", "repair-game-evidence", &key, report_id])?;
    // 维修后的报告要重新核对业务库和可信头，不以命令退出码代替读回。
    let current = row(&refreshed, "installed-game", &key);
    assert_eq!(current["state"], "consistent");
    assert!(current["repairableGameEvidence"].is_null());
    assert_eq!(row(&refreshed, "database", "schema")["state"], "consistent");
    assert_eq!(read_fixture(&object)?, integrity);
    assert_eq!(read_fixture(missing)?, plan);
    assert_eq!(read_fixture(root.join("cache/integrity.jsonl"))?, integrity);
    assert_eq!(read_fixture(db(&h))?, business_db);
    assert_eq!(h.head_versions("installed-game", &key)?, head);
    // 原件必须是交换保留下来的 inode，不能用一份同内容副本替代。
    let retained = retained_game_object(&object)?;
    assert_eq!(fs::metadata(&retained)?.ino(), original_inode);
    assert_eq!(read_fixture(retained)?, b"broken");
    Ok(())
}

fn retained_game_object(object: &Path) -> Result<PathBuf> {
    let entries = fs::read_dir(object.parent().context("恢复副本无父目录")?)?.collect::<std::io::Result<Vec<_>>>()?;
    let mut retained = entries.into_iter().filter(|entry| entry.file_name().as_encoded_bytes().starts_with(b".game-evidence-"));
    let original = retained.next().context("维修未保全原损坏文件")?;
    assert!(retained.next().is_none(), "不应重新交换已保全的原件");
    Ok(original.path())
}

#[test]
fn game_archive_repair_resumes_from_published_copy_after_index_failure() -> Result {
    let h = Home::new()?;
    let GameEvidence { integrity, .. } = game(&h, false)?;
    let key = format!("{GAME}/{JOB}");
    let digest = hash(&integrity);
    let object = damage_object(&h, &digest, b"damaged")?;
    let old_inode = fs::metadata(&object)?.ino();
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    // 拒绝对象索引结算，让实际交换成功后保留可复核断点。
    index.execute_batch(&format!(
        "CREATE TRIGGER obstruct_archive_index BEFORE UPDATE OF ino ON objects WHEN OLD.digest='{digest}'
         BEGIN SELECT RAISE(ABORT, 'repair interrupted'); END;"
    ))?;
    let report = h.check()?;
    let id = report["reportId"].as_str().context("缺少维修报告标识")?;
    // 从真实子进程回执确认只发布了文件、未完成索引结算。
    let failure = h
        .command()
        .args(["ui-metadata", "repair-game-evidence", &key, id])
        .env("SSMT4_NATIVE_LOG_PIPE", "1")
        .env("SSMT4_OPERATION_ID", "c07649cc-e29c-40ab-95d9-163b56cc73b2")
        .output()?;
    assert!(!failure.status.success());
    let stderr = String::from_utf8_lossy(&failure.stderr);
    let issue = stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|frame| frame["kind"] == "businessError")
        .context("缺少维修中断回执")?;
    assert_eq!(issue["errorCode"], "METADATA_GAME_EVIDENCE_PARTIAL");
    // 发布成功但索引失败不计完成；重开才可以核对并消费断点。
    assert_eq!(issue["errorParams"]["completed"], "0");
    assert_eq!(read_fixture(&object)?, integrity);
    let new_inode = fs::metadata(&object)?.ino();
    assert_ne!(new_inode, old_inode);
    assert_eq!(fs::metadata(retained_game_object(&object)?)?.ino(), old_inode);
    index.execute_batch("DROP TRIGGER obstruct_archive_index")?;
    // 新报告仍须识别已发布但未结算的副本，继续维修不能再交换一次。
    let report = h.check()?;
    assert_eq!(row(&report, "installed-game", &key)["repairableGameEvidence"], true);
    let id = report["reportId"].as_str().context("缺少断点维修标识")?;
    let refreshed = h.json(&["ui-metadata", "repair-game-evidence", &key, id])?;
    assert_eq!(row(&refreshed, "installed-game", &key)["state"], "consistent");
    assert_eq!(fs::metadata(&object)?.ino(), new_inode);
    assert_eq!(read_fixture(retained_game_object(&object)?)?, b"damaged");
    Ok(())
}

#[test]
fn game_archive_repair_rejects_stale_damage_and_missing_original() -> Result {
    let h = Home::new()?;
    let GameEvidence { root, integrity } = game(&h, false)?;
    let key = format!("{GAME}/{JOB}");
    let object = damage_object(&h, &hash(&integrity), b"first damage")?;
    let report = h.check()?;
    // 在同一 inode 写入不同损坏正文后，旧检查不能继续授权。
    let old = report["reportId"].as_str().context("缺少维修报告标识")?;
    write_fixture(&object, b"subsequent damage")?;
    h.reject(&["ui-metadata", "repair-game-evidence", &key, old])?;
    assert_eq!(read_fixture(&object)?, b"subsequent damage");
    // 原安装清单也丢失后，不得用损坏归档反推可信字节。
    fs::remove_file(root.join("cache/integrity.jsonl"))?;
    let report = h.check()?;
    let current = report["reportId"].as_str().context("缺少原件丢失报告标识")?;
    assert!(row(&report, "installed-game", &key)["repairableGameEvidence"].is_null());
    h.reject(&["ui-metadata", "repair-game-evidence", &key, current])?;
    assert_eq!(read_fixture(object)?, b"subsequent damage");
    Ok(())
}
