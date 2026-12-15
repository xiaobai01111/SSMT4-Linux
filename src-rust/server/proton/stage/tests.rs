//! 工作树身份、外部文件与业务日志用真实目录验证；测试本身不调用下载器。

use super::*;
use crate::server::proton::kind::Kind;
use std::{fs, os::unix::fs::symlink, path::PathBuf};

// 测试涉及多个内容相似的目录；
// 错误里保留实际路径，区分夹具错误和恢复错误。
fn contents(path: PathBuf, data: &[u8]) -> io::Result<()> {
    let result = fs::write(&path, data);
    result.map_err(|e| io::Error::new(e.kind(), format!("写入 {}：{e}", path.display())))
}

fn expect_contents(path: PathBuf, expected: &[u8]) -> io::Result<()> {
    let bytes = fs::read(&path)?;
    assert_eq!(bytes, expected, "{}", path.display());
    Ok(())
}

fn move_directory(old: &Path, new: &Path) -> io::Result<()> {
    let moved = fs::rename(old, new);
    moved.map_err(|e| io::Error::new(e.kind(), format!("移动 {} 到 {}：{e}", old.display(), new.display())))
}

fn workspace(root: &Path) -> io::Result<(Private, File)> {
    let path = root.join("41");
    fs::create_dir(&path)?;
    let archive = File::create_new(path.join("archive"))?;
    // 数字目录已经包含其他账本；非空不能使工作区失效，也不能授权清理这些文件。
    contents(path.join("job.json"), b"job")?;
    let directory = File::open(&path)?;
    let kind = Kind::resolve("dxvk")?;
    Ok((Private { directory, path, kind }, archive))
}

fn create_stage(private: &Private, archive: &File) -> io::Result<PathBuf> {
    let stage = Stage::begin(private, archive)?;
    assert_eq!(stage.private.kind.label(), "DXVK");
    Ok(private.path.join("DXVK").join(stage.name))
}

#[test]
fn replay_replaces_only_the_recorded_partial_tree() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let (private, archive) = workspace(root.path())?;
    let abandoned = create_stage(&private, &archive)?;
    contents(abandoned.join("partial"), b"partial")?;
    // 形似本任务暂存的兄弟目录仍属于用户；
    // 不能用前缀扫描代替已冻结的身份。
    let outside = private.path.join("DXVK/unpack-0000000000000000");
    fs::create_dir(&outside)?;
    contents(outside.join("mine"), b"keep")?;
    let current = create_stage(&private, &archive)?;
    assert!(!abandoned.try_exists()?);
    assert_ne!(abandoned, current);
    // 改名模拟发布成功但尚未清理时掉电，重放不得再去找旧路径下的完整版本。
    move_directory(&current, &root.path().join("installed"))?;
    private.sync_prior()?;
    private.clean_published(None)?;
    // 第二次重放不再有正文与阶段日志，也不能波及已移动的版本和其他日志。
    private.clean_published(None)?;
    assert!(!private.path.join("archive").try_exists()?);
    assert!(!private.path.join(JOURNAL).try_exists()?);
    expect_contents(outside.join("mine"), b"keep")?;
    expect_contents(private.path.join("job.json"), b"job")?;
    Ok(())
}

#[test]
fn substituted_kind_does_not_redirect_recursive_cleanup() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let (private, archive) = workspace(root.path())?;
    let stage = create_stage(&private, &archive)?;
    contents(stage.join("unpacked"), b"original")?;
    let old = root.path().join("detached");
    let kind = private.path.join("DXVK");
    move_directory(&kind, &old)?;
    // 即使符号链接指回相同 inode，也不是允许写入或递归清理的真实路径。
    symlink(&old, &kind)?;
    let error = Stage::begin(&private, &archive).err().expect("类别目录链接应拒绝恢复");
    assert!(matches!(rustix::io::Errno::from_io_error(&error), Some(Errno::LOOP | Errno::NOTDIR)), "{error}");
    expect_contents(stage.join("unpacked"), b"original")?;
    assert!(private.path.join(JOURNAL).is_file());
    Ok(())
}
