//! 验证重启能分别处理已有发布证据、单任务损坏和其它正常任务。

use super::reconcile_tests::Fixture;
use super::tests::{assert_file_bytes, move_fixture, reopen_store, write_fixture};
use super::*;
use crate::server::task_cache;
use std::{fs, path::Path};

const PAYLOAD: &[u8] = b"archive";

// 保存独立的健康任务，用来识别恢复是否因单项本地记录而提前退出。
fn add_pending(fixture: &Fixture, name: &str) -> io::Result<TaskId> {
    let target = Target::anchor(&fixture.root.path().join("external").join(name))?;
    let spec = DownloadSpec::new("https://example.test/pending", target.path());
    fixture.database.reserve(&target, &spec, None)
}

fn renamed_fixture() -> io::Result<Fixture> {
    // 使用生产发布意图和实际 rename，只停在同步目录前的窗口。
    let fixture = Fixture::new()?;
    fixture.recorded_publication()?;
    fixture.stage.rename_data(&fixture.target)?;
    Ok(fixture)
}

// 旧目录及其内容保留在另一名称下；原路径重新创建，不能继承先前的身份。
fn replace_directory(path: &Path, preserved: &Path) -> io::Result<()> {
    move_fixture(path, preserved)?;
    fs::create_dir(path)
}

// 一个任务的冲突不能阻塞健康任务，也不能把健康任务的记录交给冲突任务。
fn assert_isolated_conflict(fixture: &Fixture, pending: TaskId) -> io::Result<()> {
    let tasks = fixture.database.recover()?;
    let [damaged, survivor] = tasks.try_into().ok().expect("两条受检任务");
    assert_eq!((damaged.key.task, damaged.phase), (fixture.key.task, Phase::RecoveryConflict));
    assert_eq!((survivor.key.task, survivor.phase), (pending, Phase::Queued));
    Ok(())
}

#[test]
fn changed_stage_directory_after_rename_is_a_local_conflict() -> io::Result<()> {
    let fixture = renamed_fixture()?;
    let original_path = fixture.staged().parent().unwrap().to_owned();
    replace_directory(&original_path, &original_path.with_extension("old"))?;
    let pending = add_pending(&fixture, "healthy")?;
    assert_isolated_conflict(&fixture, pending)?;
    assert!(original_path.exists());
    Ok(())
}

#[test]
fn an_unproven_device_cannot_claim_a_renamed_file_with_the_original_inode() -> io::Result<()> {
    let fixture = renamed_fixture()?;
    // 文件内容与 inode 都未变化，只改夹具中的设备号；未经证明不能接管发布。
    let dir = fixture.database.dir(fixture.key.task)?;
    let mut record = checked_record(&dir, fixture.key)?;
    record.stage.as_mut().unwrap().data.0 = u64::MAX;
    cache::write_json(&dir, "transfer.json", &record)?;
    let restored = reopen_store(fixture.root.path());
    assert_eq!(restored.recover()?[0].phase, Phase::RecoveryConflict);
    assert_file_bytes(fixture.target.path(), PAYLOAD)?;
    assert!(fixture.staged().parent().unwrap().is_dir());
    Ok(())
}

#[test]
fn a_recovered_live_location_holds_and_releases_a_renamed_parent() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let dir = fixture.database.dir(fixture.key.task)?;
    let mut record = checked_record(&dir, fixture.key)?;
    let current = fixture.target.location()?;
    record.location.0.0 = u64::MAX;
    let mut index = Index::default();
    index.hold(&record, current)?;
    // 原路径已消失，新的路径仍指向同一父目录与叶名。
    let moved = fixture.root.path().join("renamed");
    move_fixture(fixture.target.path().parent().unwrap(), &moved)?;
    let other = Target::anchor(&moved.join("payload"))?;
    assert_eq!(index.owner(&other)?, Some(fixture.key.task));
    index.release(&record);
    assert_eq!(index.owner(&other)?, None);
    Ok(())
}

#[test]
fn replacing_the_destination_folder_never_redirects_publication() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.recorded_publication()?;
    let original = fixture.target.path().parent().unwrap();
    let moved = fixture.root.path().join("original");
    replace_directory(original, &moved)?;
    // 保留原暂存，也不覆盖同名目录中现有的用户文件。
    write_fixture(fixture.target.path(), b"user file")?;
    let recovered = reopen_store(fixture.root.path()).recover()?;
    assert_eq!(recovered[0].phase, Phase::RecoveryConflict);
    assert_file_bytes(fixture.target.path(), b"user file")?;
    assert_file_bytes(moved.join(fixture.stage.name()).join("data"), PAYLOAD)?;
    Ok(())
}

#[test]
fn real_directory_cleanup_error_keeps_publication_pending() -> io::Result<()> {
    let fixture = renamed_fixture()?;
    // 文件系统拒绝 rmdir 一个非空目录，待核验记录仍须保有确定的发布证据。
    let obstruction = fixture.staged().with_file_name("remaining");
    write_fixture(&obstruction, b"evidence")?;
    // 带未知内容的目录仍须保留给调用者判断。这里只让真实 rmdir 失败。
    let blocked = fixture.database.recover().err().expect("真实目录清理错误");
    assert_eq!(blocked.kind(), io::ErrorKind::DirectoryNotEmpty);
    assert_eq!(fixture.database.with_record(fixture.key, |_, record| Ok(record.phase))?, Phase::Publishing);
    assert_file_bytes(fixture.target.path(), PAYLOAD)?;
    // 测试仅清除自己创建的阻挡项，然后通过同一个恢复入口重试。
    fs::remove_file(obstruction)?;
    assert_eq!(fixture.database.recover()?[0].phase, Phase::Completed);
    Ok(())
}

#[test]
fn broken_request_and_manifest_do_not_block_a_healthy_task() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let broken_manifest = add_pending(&fixture, "broken-manifest")?;
    let healthy = add_pending(&fixture, "healthy")?;
    let directory = fixture.database.dir(fixture.key.task)?;
    let invalid_source = DownloadSpec::new("ftp://example.test/invalid", fixture.target.path());
    request::save(&directory, fixture.key.task, &invalid_source)?;
    // 另一条请求使用正常地址，但清单缺少覆盖正文的摘要。
    let invalid_manifest = DownloadSpec {
        chunks: Some(super::super::ChunkManifest { length: 4, chunk_size: 4, hashes: Vec::new() }),
        ..DownloadSpec::new("https://example.test/pending", fixture.target.path().with_file_name("broken-manifest"))
    };
    request::save(&fixture.database.dir(broken_manifest)?, broken_manifest, &invalid_manifest)?;
    let [bad_source, bad_manifest, survivor] = fixture.database.recover()?.try_into().ok().expect("三条受检任务");
    assert_eq!((bad_source.key.task, bad_source.phase), (fixture.key.task, Phase::RecoveryConflict));
    assert_eq!((bad_manifest.key.task, bad_manifest.phase), (broken_manifest, Phase::RecoveryConflict));
    assert_eq!((survivor.key.task, survivor.phase), (healthy, Phase::Queued));
    Ok(())
}

#[test]
fn paused_complete_stream_retains_only_an_eof_that_still_matches_the_file() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.database.record_eof(fixture.key, fixture.stage.file(), PAYLOAD.len() as u64)?;
    fixture.database.set_phase(fixture.key, Change { phase: Phase::Pausing, intent: Some(Intent::Pause), error: None })?;
    // 关闭重开后，用户继续所需的 EOF 保存在恢复结果中，最终文件仍未发布。
    // 用独立实例重开日志，避免依赖上次运行中的快照。
    let paused = reopen_store(fixture.root.path()).recover()?;
    assert_eq!(paused[0].phase, Phase::Paused);
    assert_eq!(paused[0].sequential_eof, Some(PAYLOAD.len() as u64));
    assert!(!fixture.target.path().exists());
    // 剩余可见字节较短时，复用 EOF 会把截断后的正文误当成完整文件。
    fixture.stage.file().set_len(1)?;
    // 二次恢复取得独立结果，该任务确认为冲突后持久 EOF 不再交给调度。
    let [damaged] = reopen_store(fixture.root.path()).recover()?.try_into().ok().expect("仅一条受检任务");
    assert_eq!(damaged.phase, Phase::RecoveryConflict);
    assert_eq!(damaged.sequential_eof, None);
    Ok(())
}

#[test]
fn incomplete_reservation_never_owns_a_target_or_reuses_its_id() -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir()?;
    let db = super::tests::new_cache(root.path())?;
    let cache = root.path().join("cache");
    let abandoned = TaskId(task_cache::allocate(&cache)?);
    let dir = db.dir(abandoned)?;
    // 请求已提交，但 transfer.json 尚未出现。
    // 原始 Linux 叶名不能经过有损 UTF-8 转换。
    let path = root.path().join(std::ffi::OsStr::from_bytes(b"archive-\xff"));
    let target = Target::anchor(&path)?;
    let spec = DownloadSpec::new("https://example.test/archive", &path);
    request::save(&dir, abandoned, &spec)?;
    assert!(db.recover()?.is_empty());
    let id = db.reserve(&target, &spec, None)?;
    assert!(id > abandoned);
    let restored = reopen_store(root.path()).recover()?;
    assert_eq!(restored.len(), 1);
    assert_eq!((restored[0].key.task, &restored[0].path), (id, &path));
    assert_eq!(restored[0].spec.as_ref().unwrap().target, path);
    assert!(dir.join("request.json").is_file());
    Ok(())
}

#[test]
fn a_valid_request_copied_from_another_task_cannot_rebind_its_target() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let healthy = add_pending(&fixture, "healthy")?;
    let dir = fixture.database.dir(fixture.key.task)?;
    // 复制一份语法、内容都有效的请求，唯一不符的是该编号不拥有受害目标。
    fs::copy(fixture.database.dir(healthy)?.join("request.json"), dir.join("request.json"))?;
    assert_isolated_conflict(&fixture, healthy)?;
    assert!(!fixture.target.path().exists());
    Ok(())
}
