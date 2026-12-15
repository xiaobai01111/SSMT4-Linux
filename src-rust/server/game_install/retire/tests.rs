//! 使用隔离数据库和临时目录重现真实改名中断；不读取用户布局，也不接触正式游戏。

use super::*;
use crate::server::{database::Database, download::object_identity, filesystem::FileMark};
use rusqlite::params;
use std::{fs, os::unix::fs::symlink};

const STAGE: &str = ".game-retire-AbCdEf9876543210";

// 数值身份只用于隔离夹具。每次改动必须恰好命中一行，否则后面的授权断言可能是假阳性。
fn set(db: &Connection, sql: &str, args: impl rusqlite::Params) -> io::Result<()> {
    let changed = db.execute(sql, args).map_err(io::Error::other)?;
    assert_eq!(changed, 1, "夹具未写入预期的一条凭据");
    Ok(())
}

fn place(dir: &Path, name: &str, body: &str) -> io::Result<()> {
    let created = fs::write(dir.join(name), body);
    created.map_err(|e| io::Error::new(e.kind(), format!("布置测试替代物 {name}：{e}")))
}

fn item(db: &Connection, dir: &Path, name: &str) -> io::Result<()> {
    let parent = object_identity(&File::open(dir)?)?;
    let mut mark = FileMark::capture(&File::create(dir.join(name))?)?;
    // 模拟重新开机时 Linux 改分挂载号，同一原卷仍经内核逐级禁止越界。
    mark.identity.2 ^= 1;
    let sql = "INSERT INTO game_retirement_files VALUES(1,-1,?1,?2,?3)";
    set(db, sql, params![parent, name, serde_json::to_string(&mark)?])
}

#[test]
fn resumes_moved_leaf_and_keeps_changed_linked_or_unclaimed_objects() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let task = File::open(dir)?;
    let database = Database::open_at(&dir.join("state.sqlite")).map_err(io::Error::other)?;
    let db = database.read_connection().map_err(io::Error::other)?;
    fs::create_dir(dir.join(STAGE))?;
    let stage = object_identity(&File::open(dir.join(STAGE))?)?;
    set(db, "INSERT INTO game_retirements(job_id,stage_name,stage_id) VALUES(1,?1,?2)", params![STAGE, stage])?;
    for name in ["plan.json", "deploy.json", "installer-exit.json", "installer-media.json"] {
        item(db, dir, name)?;
    }
    // 第一次宿主已经移动 plan，但未同步、未删隔离物、也未在库中结清。
    let moved = fs::rename(dir.join("plan.json"), dir.join(STAGE).join("-1-plan.json"));
    moved.map_err(|e| io::Error::new(e.kind(), format!("设置已隔离但尚未结账的窗口：{e}")))?;
    place(dir, "plan.json", "后来占用原名的文件")?;
    // 单链接约束及禁止跟随链接独立于名称；同一批剩余合法条目仍须正常退役。
    fs::hard_link(dir.join("installer-exit.json"), dir.join("other"))?;
    fs::remove_file(dir.join("installer-media.json"))?;
    symlink("other", dir.join("installer-media.json"))?;
    place(dir, "retry-99.json", "未知文件")?;
    assert_eq!(state(db, 1)?, Some(false));
    release::drain(db, 1, &task)?;
    assert!(prepared(db, 1)? && state(db, 1)? == Some(true));
    assert!(!dir.join(STAGE).exists() && !dir.join("deploy.json").exists());
    assert_eq!(fs::read_to_string(dir.join("plan.json"))?, "后来占用原名的文件");
    assert!(dir.join("installer-exit.json").exists() && dir.join("installer-media.json").is_symlink());
    assert_eq!(fs::read_to_string(dir.join("retry-99.json"))?, "未知文件");
    Ok(())
}

#[test]
fn publishing_requires_both_archives_and_exact_success_history() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("7");
    fs::create_dir(&path)?;
    let task = File::open(&path)?;
    let database = Database::open_at(&temp.path().join("state.sqlite")).map_err(io::Error::other)?;
    let db = database.read_connection().map_err(io::Error::other)?;
    let id = object_identity(&task)?;
    let digest = "ab".repeat(32);
    let record = serde_json::json!({"id":7,"directory":id,"plan_sha256":digest,"phase":"publishing",
        "settled":false,"total":4,"folder":"original","game_id":"game","transfer_count":1,"first_transfer":8});
    set(db, "INSERT INTO download_tasks(job_id,kind,record,updated_ns) VALUES(7,'game',?1,0)", [record.to_string()])?;
    set(db, "INSERT INTO game_installed_metadata(job_id,plan_sha256,plan_bytes) VALUES(7,?1,x'00')", [&digest])?;
    assert!(scope(db, 7, &task).is_err());
    // 两类长期数据必须同时匹配；只有完成历史、只有计划，均不授权删除。
    set(
        db,
        "INSERT INTO game_media_snapshots(job_id,task_identity,plan_sha256,ended_seconds,ended_nanos) VALUES(7,?1,?2,0,0)",
        params![id, digest],
    )?;
    assert!(scope(db, 7, &task)?.is_none());
    assert!(authorize(db, 7).is_err());
    let failed = "INSERT INTO install_history(job_id,kind,release_id,phase,display_name,total_bytes)
        VALUES(7,'game','game','failed','original',4)";
    set(db, failed, [])?;
    assert!(authorize(db, 7).is_err());
    // 正式登记可能在安装退役时已被卸载；完整成功历史和原快照仍可结清缓存，但无权动游戏。
    set(db, "UPDATE install_history SET phase='complete' WHERE job_id=7", [])?;
    authorize(db, 7)?;
    // 长期资料已归档，但缓存中没有可核验的原计划。空清单也要永久短路，不能下次重新认领。
    let captured = prepare(db, temp.path(), (7, None));
    captured.map_err(|e| io::Error::new(e.kind(), format!("提交空清单失败：{e}")))?;
    place(&path, "deploy.json", "后来补入的文件")?;
    release::drain(db, 7, &task)?;
    assert_eq!(state(db, 7)?, Some(true));
    assert!(path.join("deploy.json").exists());
    // 同一编号引用的库行并没有换绑到另一临时目录。
    let other = tempfile::tempdir()?;
    let replacement = File::open(other.path())?;
    assert!(scope(db, 7, &replacement).is_err());
    Ok(())
}
