//! 模拟两个发布断点，不打开浏览器或触碰真实存储。
use super::*;
use crate::server::{filesystem::volume, metadata::plan};
use serde_json::json;

// 夹具写失败时报告具体位置，不把环境问题误判为目录补偿失败。
fn write_fixture(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    let written = fs::write(path, bytes);
    written.map_err(|error| io::Error::new(error.kind(), format!("无法写入 Chromium 测试夹具 {}：{error}", path.display())))
}

#[test]
fn retry_publishes_only_the_recorded_stage_and_keeps_conflicting_entries() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = Root::open_owned(temp.path().to_owned())?;
    // 空目标只验证目录发布协议，测试无需启动浏览器进程。
    let targets = Targets::new();
    let journal = stage_profile(&root, None, &targets)?;
    let path = temp.path().join(PROFILE_DIR);
    write_fixture(&path, b"unrelated")?;
    // 已生成恢复日志而活动名被抢占，重试不得覆盖文件或误认已发布。
    assert!(journal.publish(&root, None, Some(&targets)).is_err());
    assert!(journal.staged(&root)?.is_some());
    let preserved = fs::read(&path)?;
    assert_eq!(preserved, b"unrelated");
    fs::remove_file(&path)?;
    let installed = journal.publish(&root, None, Some(&targets))?;
    assert_eq!(installed.identity, journal.identity);
    assert!(journal.staged(&root)?.is_none());
    // 保留 inode 但移除发布凭据；下一轮不能把这个路径当作自己的发布结果。
    fs::remove_file(path.join(TOKEN))?;
    assert!(journal.publish(&root, None, Some(&targets)).is_err());
    assert!(path.is_dir());
    Ok(())
}

#[test]
fn compensation_io_failure_preserves_both_assets_and_blocks_reopened_publication() -> io::Result<()> {
    for fails in [false, true] {
        exercise_compensation(fails)?;
    }
    Ok(())
}

fn exercise_compensation(fails: bool) -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = Root::open_owned(temp.path().to_owned())?;
    let active = temp.path().join(PROFILE_DIR);
    fs::create_dir(&active)?;
    write_fixture(&active.join("original"), b"browser data")?;
    let original = root.original(PROFILE_DIR)?.ok_or_else(stale)?;
    let plan = ProfilePlan { fingerprint: "confirmed".into(), manifest: "backup".into(), original: Some(original.clone()), items: vec![] };

    let targets = Targets::new();
    let journal = stage_profile(&root, Some(&original), &targets)?;
    let archived = temp.path().join(archive_name(journal.id));
    let staged_path = temp.path().join(stage_name(journal.id));
    let index = temp.path().join("index.sqlite3");
    let mut db = Connection::open(&index).map_err(sql)?;
    db.execute_batch(include_str!("../../../index.sql")).map_err(sql)?;
    // 写入可续作日志，同时保留一个与浏览器无关的可信头，以检查补偿的影响范围。
    save(&db, &root.key, &original.identity)?;
    save(&db, PROFILE_PLAN, &plan)?;
    save(&db, STAGE, &journal)?;
    save(&db, PUBLISHING, true)?;
    let seeded = db.execute("INSERT INTO heads(kind,key,generation) VALUES('config-home-games','global',7)", []);
    seeded.map_err(sql)?;
    // 从已保全原件、尚未发布暂存的预设阶段进入补偿，不接触真实档案。
    journal.archive_original(&root, &original)?;
    let confirmed = Confirmed::new(&root, &original.identity, &plan);
    let result = confirmed.abandon_unpublished(&mut db, &journal, |root, archive| {
        if fails {
            // 模拟回移系统调用失败前，另一连接必须已看到持久的保护记录。
            let reader = Connection::open(&index).map_err(sql)?;
            assert_eq!(compensation_root(&reader)?.as_deref(), Some(root.key.as_str()));
            return Err(io::Error::from_raw_os_error(libc::EROFS));
        }
        return_original(root, archive)
    });
    if !fails {
        result?;
        // 成功回移必须恢复原字节，且不留下仍可执行的暂存或保护标记。
        let restored = fs::read(active.join("original"))?;
        assert_eq!(restored, b"browser data");
        assert!(!archived.try_exists()? && !staged_path.try_exists()?);
        assert_eq!(compensation_root(&db)?, None);
        assert!(!staged(&db)?);
        return Ok(());
    }

    let failure = result.unwrap_err();
    assert_eq!(failure.kind(), io::ErrorKind::ReadOnlyFilesystem);
    drop(db);
    // 重开索引模拟进程退出：暂停续作不能只靠调用者内存里的错误。
    let db = Connection::open(index).map_err(sql)?;
    let error = staged(&db).unwrap_err();
    assert!(is_compensation_issue(&error), "{error}");
    assert_eq!(
        serde_json::to_value(plan::progress(&db)?)?,
        json!({"scope":"browser","phase":"publishing","items":[],"blocker":COMPENSATION_BLOCKER}),
    );
    // 未核对到公开后态时，待办、原绑定与时间回执保持原状。
    assert!(state::<ProfilePlan>(&db, PROFILE_PLAN)? == Some(plan));
    assert!(state::<Journal>(&db, STAGE)?.as_ref() == Some(&journal));
    assert_eq!(state::<String>(&db, &root.key)?.as_deref(), Some(original.identity.as_str()));
    assert_eq!(state::<u64>(&db, "browserProfileRebuiltAt")?, None);
    assert!(!active.try_exists()?);
    // 失败须完整保留原件和用于辨认暂存档案的凭据。
    let preserved = fs::read(archived.join("original"))?;
    assert_eq!(preserved, b"browser data");
    let token = fs::read(staged_path.join(TOKEN))?;
    assert_eq!(token.as_slice(), journal.id.as_bytes());

    let objects = ObjectDirectory::temporary(temp.path())?;
    // 同一根的待办状态和档案绑定都必须报告持久阻断。
    let blocked = root.binding(&db, &objects).unwrap_err();
    assert!(is_compensation_issue(&blocked), "{blocked}");
    assert_other_volume_open((&db, &objects), &root)?;
    // 补偿失败也不能清理另一业务域的可信头。
    let generation =
        db.query_row("SELECT generation FROM heads WHERE kind='config-home-games' AND key='global'", [], |r| r.get::<_, i64>(0));
    assert_eq!(generation.map_err(sql)?, 7);
    Ok(())
}

fn assert_other_volume_open((db, objects): (&Connection, &ObjectDirectory), root: &Root) -> io::Result<()> {
    // 补偿只暂停原数据根；另一卷上的 Chromium 绑定和字节均不得受影响。
    // 用独立挂载而非同卷临时目录，覆盖卷身份不同时的处理。
    let volume = tempfile::tempdir_in("/dev/shm")?;
    let other = Root::open_owned(volume.path().to_owned())?;
    assert_ne!(volume::identify(&root.directory)?, volume::identify(&other.directory)?);
    let other_path = volume.path().join(PROFILE_DIR);
    fs::create_dir(&other_path)?;
    write_fixture(&other_path.join("unrelated"), b"separate drive")?;
    let other_profile = other.original(PROFILE_DIR)?.ok_or_else(stale)?;
    save(db, &other.key, &other_profile.identity)?;
    assert_eq!(other.binding(db, objects)?.as_deref(), Some(other_profile.identity.as_str()));
    let unrelated = fs::read(other_path.join("unrelated"))?;
    assert_eq!(unrelated, b"separate drive");
    Ok(())
}
