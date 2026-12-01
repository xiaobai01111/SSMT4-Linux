//! 混合任务真实写入同一张表，验证游戏父任务不能夺取其他下载的编号。

use super::*;

#[test]
fn game_recovery_cannot_adopt_or_overwrite_another_kind() -> Test {
    let f = Fixture::new()?;
    let mut game = f.insert("paused")?;
    let id = JOB + 1;
    // 故意混入同一目录身份和无效子编号；若错按游戏解析，两处检查都会暴露问题。
    let other = json!({"id":id,"release_id":"fixture","filename":"setup.exe","size":7,
        "directory":game["directory"],"first_transfer":1});
    let text = other.to_string();
    let sql = "INSERT INTO download_tasks(job_id,kind,record,updated_ns) VALUES(?1,'launcher_installer',?2,0)";
    let inserted = f.db.execute(sql, params![id, text])?;
    assert_eq!(inserted, 1);
    assert_eq!(high_water(&f.db)?, id);
    assert_eq!(load_from::<Value>(&f.db, JOB, &f.dir)?, Some(game.clone()));
    assert_eq!(load_from::<Value>(&f.db, id, &f.dir)?, None);
    assert!(!members_retired(&f.db, id, &f.dir)?);
    game["id"] = json!(id);
    assert!(save(&f.db, (id, &f.dir), &game).is_err());
    // 同号旧文件不能夺走其他下载占用的编号，失败也必须保留旧文件。
    task_cache::save(&f.dir, LEGACY.as_ref(), &game)?;
    let restored = restore::<Value>(&f.db, (id, &f.dir), |_| Ok(()));
    assert!(restored.is_err());
    assert_eq!(load_legacy::<Value>(id, &f.dir)?, Some(game));
    let sql = "SELECT record FROM download_tasks WHERE job_id=?1 AND kind='launcher_installer'";
    let saved: String = f.db.query_row(sql, [id], crate::server::database::first_column)?;
    assert_eq!(saved, text);
    Ok(())
}
