//! 测试同一原件在卷改号后可重开历史快照；卷见证不能替代对象身份。
use super::super::volume::{download_witness, foreign_witness, renumber, saved, write_numbered_marker};
use super::{
    GAME, GameEvidence, Home, JOB, Result, db, game, game_before_baseline, includes, legacy_object, move_fixture, read_fixture, row,
    write_fixture,
};
use anyhow::Context;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

const KIND: &str = "installed-game";

// 已存快照、原数据库值和历史设备号分别留作回读，避免夹具自己更新预期。
struct Historical {
    original: String,
    historical: String,
    old: u64,
    body: Vec<u8>,
    cache: Vec<u8>,
}

fn key() -> String {
    format!("{GAME}/{JOB}")
}

// 从同一任务读取本体和外置缓存绑定，不能让测试回读到新的安装代次。
fn catalog(db: &Connection) -> Result<(Vec<u8>, Vec<u8>)> {
    Ok(db.query_row(
        "SELECT body_id,cache_id FROM game_installations JOIN game_installed_metadata USING(job_id) WHERE job_id=?1",
        [JOB],
        |r| r.try_into(),
    )?)
}

impl Historical {
    fn seed(h: &Home, db: &Connection) -> Result<Self> {
        let (mut body, mut cache) = catalog(db)?;
        let original = h.current_digest(KIND, &key())?.context("missing trusted game baseline")?;
        let mut value: Value = serde_json::from_slice(&read_fixture(h.metadata().join("objects").join(&original))?)?;
        // 只置换设备号；inode、创建时间、收据内容均来自真正的已发布原件。
        let old = value["marker"][0].as_u64().context("missing receipt device")? ^ 1;
        let bytes = old.to_le_bytes();
        for offset in [0, 32] {
            body[offset..offset + 8].copy_from_slice(&bytes);
        }
        // 目录绑定为定长小端格式，两个 32 字节段分别归属任务目录及本体。
        cache[..8].copy_from_slice(&bytes);
        value["binding"] = json!(body);
        value["marker"][0] = json!(old);
        value["cache"][0] = json!(old);
        let index = Connection::open(h.metadata().join("index.sqlite3"))?;
        let historical = legacy_object(h, &index, &value)?;
        // 新快照继续引用真实的冻结计划和校验清单，不另造子件掩盖证据缺失。
        index.execute("INSERT INTO links(parent,child) SELECT ?1,child FROM links WHERE parent=?2", params![historical, original])?;
        point_head(&index, (&historical, &original))?;
        db.execute("UPDATE game_installations SET body_id=?1 WHERE job_id=?2", params![body, JOB])?;
        db.execute("UPDATE game_installed_metadata SET cache_id=?1 WHERE job_id=?2", params![cache, JOB])?;
        Ok(Self { original, historical, old, body, cache })
    }

    fn same_volume(&self, h: &Home) -> Result {
        let live_marker = saved(h)?;
        assert_eq!(renumber(h, &mut live_marker.clone())?, self.old as i64);
        // 下载宿主尚未启动时，固定布局已认证的卷标记也可证明旧设备号。
        consistent(h, &self.historical)?;
        assert!(h.json(&["download-center-host"])?["socket"].is_string());
        // 宿主会再次发布卷标记；后续检查须从真实路径读取已编号的见证。
        write_numbered_marker(h, &live_marker)?;
        consistent(h, &self.historical)
    }
}

fn point_head(index: &Connection, (current, previous): (&str, &str)) -> Result {
    let changed =
        index.execute("UPDATE heads SET current=?1,previous=?2 WHERE kind=?3 AND key=?4", params![current, previous, KIND, key()])?;
    assert_eq!(changed, 1);
    Ok(())
}

fn consistent(h: &Home, digest: &str) -> Result {
    let report = h.check()?;
    // 没有动作还不够：可信摘要必须仍指向历史快照。
    let item = row(&report, KIND, &key());
    assert_eq!(item["state"], "consistent", "{item}");
    assert_eq!(item["actions"], json!([]), "{item}");
    assert_eq!(h.current_digest(KIND, &key())?.as_deref(), Some(digest));
    Ok(())
}

fn refused(h: &Home, reason: &str) -> Result {
    let report = h.check()?;
    // 每个替换点都必须给出对应的拒绝原因，而不是笼统报不可用。
    let item = row(&report, KIND, &key());
    assert_eq!(item["reason"], reason, "{item}");
    assert_eq!(item["actions"], json!([]), "{item}");
    Ok(())
}

#[test]
fn game_renumber_restores_old_registration_and_external_original_without_advancing_head() -> Result {
    let h = Home::new()?;
    let GameEvidence { root, integrity } = game(&h, false)?;
    let db = Connection::open(db(&h))?;
    let alias = Historical::seed(&h, &db)?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    refused(&h, "dataRecovery.reason.gameVolume")?;
    alias.same_volume(&h)?;
    // 读取历史快照及解释旧设备号都不应重写登记或升级业务库。
    assert_eq!(catalog(&db)?, (alias.body.clone(), alias.cache));
    assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?, version);

    let witness = download_witness(&h)?;
    let genuine = read_fixture(&witness)?;
    // 同设备号反例通过真的下载宿主见证注入，而不是只替换测试 JSON 报告。
    write_fixture(&witness, foreign_witness(&genuine)?)?;
    refused(&h, "dataRecovery.reason.gameVolume")?;
    // 复用现场 st_dev 仍不能推翻已明确见证的异卷。
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    point_head(&index, (&alias.original, &alias.historical))?;
    refused(&h, "dataRecovery.reason.gameVolume")?;
    point_head(&index, (&alias.historical, &alias.original))?;
    drop(index);
    write_fixture(&witness, genuine)?;

    // 外置清单与登记都缺失时，只能按原收据和原目录身份恢复。
    let receipt = root.join(".ssmt4-game.json");
    let receipt_id = receipt.metadata()?.ino();
    let original = root.join("cache/integrity.jsonl");
    fs::remove_file(&original)?;
    db.execute_batch("DELETE FROM game_installations; DELETE FROM game_installed_metadata; DELETE FROM install_history;")?;
    let report = h.check()?;
    let item = row(&report, KIND, &key());
    assert!(includes(item, "restore") && !includes(item, "accept"), "{item}");
    h.choose_item(&report, item, "restore")?;
    h.ok(&["ui-metadata", "apply"], None)?;
    let restored = fs::read(original)?;
    assert_eq!(restored, integrity);
    assert_eq!(receipt.metadata()?.ino(), receipt_id);
    assert_eq!(catalog(&db)?.0, alias.body);
    consistent(&h, &alias.historical)
}

#[test]
fn game_renumber_refuses_changed_identity_even_with_authenticated_old_device() -> Result {
    let h = Home::new()?;
    let GameEvidence { root, .. } = game(&h, false)?;
    let db = Connection::open(db(&h))?;
    let alias = Historical::seed(&h, &db)?;
    alias.same_volume(&h)?;

    // 保留旧本体以防 inode 重用，用相同正文的新目录测试身份判定。
    let body = root.join("Body");
    let kept = root.join("original-body");
    move_fixture(&body, &kept)?;
    fs::create_dir(&body)?;
    write_fixture(body.join("launcher.exe"), b"abc")?;
    refused(&h, "dataRecovery.reason.gameDirectory")?;
    fs::remove_dir_all(&body)?;
    move_fixture(kept, &body)?;

    // 同一卷与 inode 仍不足够；单独篡改出生时间测试这一条件。
    let mut wrong_birth = alias.body.clone();
    wrong_birth[56] ^= 1;
    db.execute("UPDATE game_installations SET body_id=?1 WHERE job_id=?2", params![wrong_birth, JOB])?;
    let report = h.check()?;
    let item = row(&report, KIND, &key());
    assert_eq!(item["reason"], "dataRecovery.reason.gameDirectory", "{item}");
    assert!(!includes(item, "accept"), "{item}");
    db.execute("UPDATE game_installations SET body_id=?1 WHERE job_id=?2", params![alias.body, JOB])?;

    // 收据既绑定原文件身份，也绑定精确字节；分两次独立破坏。
    let receipt = root.join(".ssmt4-game.json");
    let kept = root.join("original-receipt");
    move_fixture(&receipt, &kept)?;
    fs::copy(&kept, &receipt)?;
    refused(&h, "dataRecovery.reason.gameReceipt")?;
    move_fixture(kept, &receipt)?;
    let bytes = read_fixture(&receipt)?;
    let mut damaged = bytes.clone();
    damaged.push(b'\n');
    write_fixture(&receipt, damaged)?;
    refused(&h, "dataRecovery.reason.gameReceipt")?;
    write_fixture(&receipt, bytes)?;

    // 目录重新创建后，即使校验清单逐字节一致也不是原缓存容器。
    let cache = root.join("cache");
    let kept = root.join("original-cache");
    move_fixture(&cache, &kept)?;
    fs::create_dir(&cache)?;
    fs::copy(kept.join("integrity.jsonl"), cache.join("integrity.jsonl"))?;
    refused(&h, "dataRecovery.reason.gameCacheDirectory")?;
    fs::remove_dir_all(&cache)?;
    move_fixture(kept, &cache)?;
    consistent(&h, &alias.historical)
}

fn legacy_identity(path: &Path, device: u64) -> Result<Value> {
    Ok(json!([device.to_le_bytes(), path.metadata()?.ino().to_le_bytes()].concat()))
}

#[test]
fn game_renumber_accepts_inline_legacy_only_with_independent_deploy_proof() -> Result {
    let h = Home::new()?;
    let GameEvidence { root, .. } = game_before_baseline(&h, false)?;
    let db = Connection::open(db(&h))?;
    // 旧内联登记没有现代绑定字段，只能用独立部署见证建立首次可信头。
    db.execute_batch(
        "UPDATE game_installations SET body_id=NULL,integrity_sha256=NULL;
         UPDATE game_installed_metadata SET integrity_sha256=NULL,integrity_path=NULL,cache_id=NULL;",
    )?;
    let digest: String = db.query_row("SELECT plan_sha256 FROM game_installations WHERE job_id=?1", [JOB], |r| r.get(0))?;
    let task = h.root().join("cache").join(JOB.to_string());
    // 用精确的历史身份格式，不把现代出生时间偷偷带进旧记录。
    fs::create_dir_all(&task)?;
    let proof = |device| -> Result<Value> {
        let identity = |path: &Path| legacy_identity(path, device);
        Ok(json!({"id":JOB,"sha":digest,"task":identity(&task)?,"games":identity(&h.root().join("Game"))?,
            "game":identity(&root.join("Body"))?,"candidate":{"inode":identity(&root)?},
            "receipt":{"file":identity(&root.join(".ssmt4-game.json"))?}}))
    };
    let deploy = task.join("deploy.json");
    let live = root.metadata()?.dev();
    write_fixture(&deploy, serde_json::to_vec(&proof(live)?)?)?;
    h.ok(&[], None)?;
    let head = h.current_digest(KIND, &key())?.context("proved legacy release was not captured")?;
    consistent(&h, &head)?;
    assert_eq!(db.query_row("SELECT body_id FROM game_installations", [], |r| r.get::<_, Option<Vec<u8>>>(0))?, None);
    // 先无见证地改设备号，再逐步恢复同卷证明，检查两个边界。
    let old = live ^ 1;
    write_fixture(&deploy, serde_json::to_vec(&proof(old)?)?)?;
    let report = h.check()?;
    let item = row(&report, KIND, &key());
    assert_eq!(item["reason"], "dataRecovery.reason.gameDirectory", "{item}");
    assert!(!includes(item, "accept"), "{item}");
    assert_eq!(renumber(&h, &mut saved(&h)?)?, old as i64);
    consistent(&h, &head)?;
    // 移除独立部署证据，确认内联记录没有因一次成功检查而获永久授权。
    fs::remove_file(deploy)?;
    let report = h.check()?;
    let item = row(&report, KIND, &key());
    assert_eq!(item["reason"], "dataRecovery.reason.gameDirectory", "{item}");
    assert!(!includes(item, "accept"), "{item}");
    Ok(())
}
