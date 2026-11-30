//! 针对子清单和总索引逐阶段验证 SIGKILL，事后由另一个 Store 实际执行恢复。

use super::*;
use std::{os::unix::fs::MetadataExt, path::Path};

struct Window {
    // 同一阶段可出现不同活动文件状态，恢复日志与两个名字分别断言。
    point: &'static str,
    phase: journal::Phase,
    manifest: ResourceVersion,
    package: ResourceVersion,
}

// 当前版本 1、新版本 4。分别观察日志和两份活动文件的实际进度。
const WINDOWS: [Window; 7] = [
    Window { point: probe::INTENT, phase: journal::Phase::Prepared, manifest: INITIAL_VERSION, package: INITIAL_VERSION },
    Window { point: probe::MANIFEST_STAGED, phase: journal::Phase::Prepared, manifest: INITIAL_VERSION, package: INITIAL_VERSION },
    Window { point: probe::MANIFEST, phase: journal::Phase::Prepared, manifest: NEW_VERSION, package: INITIAL_VERSION },
    Window { point: probe::MANIFEST_PHASE, phase: journal::Phase::Manifest, manifest: NEW_VERSION, package: INITIAL_VERSION },
    Window { point: probe::LEDGER_STAGED, phase: journal::Phase::Manifest, manifest: NEW_VERSION, package: INITIAL_VERSION },
    Window { point: probe::LEDGER, phase: journal::Phase::Manifest, manifest: NEW_VERSION, package: NEW_VERSION },
    Window { point: probe::LEDGER_PHASE, phase: journal::Phase::Ledger, manifest: NEW_VERSION, package: NEW_VERSION },
];

#[test]
fn recovers_child_publication_at_each_persistence_window() -> io::Result<()> {
    WINDOWS.iter().try_for_each(|window| verify(PROTON, window))
}

#[test]
fn recovers_final_index_at_each_persistence_window() -> io::Result<()> {
    WINDOWS.iter().try_for_each(|window| verify(INDEX, window))
}

fn verify(target: &str, window: &Window) -> io::Result<()> {
    let root = initialized()?;
    let root = root.path();
    let initial = active_version(root, target)?.expect("初始版本");
    let expected = |value| if value == INITIAL_VERSION { initial } else { value };
    let child = worker::interrupt_at(root, target, window.point)?;
    child.kill()?;
    // 先观测未恢复状态，区分阶段钩子错误和恢复逻辑错误。
    assert_eq!(log_phase(root)?, Some(window.phase), "{}", window.point);
    assert_eq!(active_version(root, target)?, Some(expected(window.manifest)));
    assert_eq!(ledger(root)?.version(target)?, Some(expected(window.package)));
    finish(root, target, expected(window.manifest))
}

fn finish(root: &Path, path: &str, version: ResourceVersion) -> io::Result<()> {
    // 恢复时无论保留旧清单还是补账本，已存在的清单 inode 都不应被改写。
    let active = root.join(ACTIVE).join(path);
    let source = File::open(&active)?;
    let inode = source.metadata()?.ino();
    let store = open_at(root)?;
    assert_eq!(store.ledger.version(path)?, Some(version));
    // 核对内容而不仅是版本；恢复不能把当时的同版本字节换成另一份。
    assert_eq!(store.contents(path)?, candidate(path, version)?);
    assert_eq!(active.metadata()?.ino(), inode);
    assert_eq!(log_phase(root)?, None);
    drop(store);
    // 无剩余意图的再次打开必须保持同一版本和原有文件。
    assert_eq!(open_at(root)?.ledger.version(path)?, Some(version));
    assert_eq!(active.metadata()?.ino(), inode);
    Ok(())
}

#[test]
fn distinguishes_absent_and_already_published_new_manifests() -> io::Result<()> {
    for point in [probe::MANIFEST_STAGED, probe::MANIFEST] {
        let root = initialized()?;
        worker::interrupt_at(root.path(), EXTRA, point)?.kill()?;
        let observed = active_version(root.path(), EXTRA)?;
        assert_eq!(observed, (point == probe::MANIFEST).then_some(NEW_VERSION));
        // 新增项的旧清单及旧账本条目均缺失；只有新文件改名成功后才补记账本。
        let store = open_at(root.path())?;
        assert_eq!(store.ledger.version(EXTRA)?, observed);
        assert_eq!(log_phase(root.path())?, None);
    }
    Ok(())
}

fn entry_count(path: &Path) -> io::Result<usize> {
    // 枚举出的错误条目不是暂存文件；不能用迭代器的 count 把它当作成功证据。
    fs::read_dir(path)?.try_fold(0, |count, entry| entry.map(|_| count + 1))
}

#[test]
fn rolls_back_a_synced_stage_without_removing_unrelated_names() -> io::Result<()> {
    let root = initialized()?;
    let dir = root.path().join(ACTIVE).join("Proton");
    let unrelated = dir.join(".ssmt4-unrelated");
    write_sample(&unrelated, b"independent file")?;
    worker::interrupt_at(root.path(), PROTON, probe::MANIFEST_STAGED)?.kill()?;
    // SIGKILL 绕过 NamedTempFile 的析构，这里确保已同步的随机暂存确实存在。
    assert_eq!(entry_count(&dir)?, 3);
    finish(root.path(), PROTON, INITIAL_VERSION)?;
    // 结清发布以后，业务入口仅使用固定名字，随机暂存不影响后续读取。
    // 不扫描和清理同前缀文件，以免把不属于本次事务的内容误当作暂存。
    assert_sample(&unrelated, b"independent file")
}

#[test]
fn another_process_waits_and_observes_recovered_version_before_skipping_stale_candidate() -> io::Result<()> {
    let root = initialized()?;
    let publisher = worker::interrupt_at(root.path(), PROTON, probe::MANIFEST)?;
    let contender = worker::waiting_at(root.path())?;
    // 两个子进程打开的是同一资源根和恢复缓存，测试不替换锁用的目录。
    // 等待者已证实锁存在，只有发布者死亡后才进入正式的恢复和业务读取。
    publisher.kill()?;
    contender.completed()?;
    finish(root.path(), PROTON, NEW_VERSION)
}

#[test]
fn ignores_uncommitted_journal_stages_after_process_death() -> io::Result<()> {
    let root = initialized()?;
    let root = root.path();
    let cache = root.join("cache/resource");
    let before = entry_count(&cache)?;
    worker::interrupt_at(root, PROTON, probe::RECORD_STAGED)?.kill()?;
    // 日志尚未改名。进程留下的暂存只出现在缓存中，不得阻碍下一次正式发布。
    assert_eq!(entry_count(&cache)?, before + 1);
    assert_eq!(log_phase(root)?, None);
    let mut store = open_at(root)?;
    assert_eq!(store.ledger.version(PROTON)?, Some(INITIAL_VERSION));
    let bytes = candidate(PROTON, NEW_VERSION)?;
    journal::publish(&mut store, PROTON, (&bytes, NEW_VERSION))?;
    assert_eq!(store.contents(PROTON)?, bytes);
    Ok(())
}
