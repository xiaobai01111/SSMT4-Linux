//! 用真实目录、原子改名和已持久日志构造每个重启窗口。
//! 同一测试先关闭日志的目录锁，重新打开时只从持久记录辨认动作。

use super::{
    Anchor, Release, identity,
    journal::{Journal, Record, State, Target},
    recover_interrupted, transaction,
};
use crate::server::{
    cache_management::{Claim, Observation, Owner, Source, Stamp, Usage, in_test_home},
    config::Config,
    filesystem::{FileMark, Isolation, UserDirs, open_existing, user_home},
    task_cache,
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    os::unix::ffi::OsStringExt,
    path::PathBuf,
    time::Duration,
};

pub(super) struct Fixture {
    // 保留原父目录句柄，可以验证用户将同名文件写入后仍指向同一个外部范围。
    pub(super) parent: File,
    pub(super) path: PathBuf,
    pub(super) target: Target,
}

impl Fixture {
    pub(super) fn new(directory: bool) -> io::Result<Self> {
        Self::named(directory, &OsString::from_vec(b"archive-\xff".to_vec()))
    }

    pub(super) fn named(directory: bool, name: &OsStr) -> io::Result<Self> {
        // 业务缓存根和普通下载的目标旁目录为不同范围，路径包含真实的非 UTF-8 名称。
        let _layout = Config::for_user()?;
        let root = task_cache::root()?;
        // 普通下载的暂存可以在缓存根之外。只凭业务父目录描述符才能找到这个对象。
        let external = user_home()?.join("outside");
        fs::create_dir_all(&external)?;
        let path = external.join(name);
        // 非空目录专门覆盖 rmdir 失败；普通文件则用于比较前后正文和 inode。
        let file = if directory {
            fs::create_dir(&path)?;
            File::create_new(path.join("keep"))?.sync_all()?;
            open_existing(&path)?
        } else {
            let mut file = File::create_new(&path)?;
            file.write_all(b"original data")?;
            file.sync_all()?;
            file
        };
        let parent = open_existing(&external)?;
        // 存原请求对应的完整 Stamp，使修改夹具能重现登记和改名之间的竞争。
        let expected = Observation {
            claim: Claim {
                owner: Owner { source: Source::Download, task: Some(17), label: "下载".into() },
                key: "17/1/data".into(),
                usage: Usage::Released(None),
                reason: String::new().into(),
            },
            path: path.clone(),
            stamp: Stamp::capture(&file)?,
        };
        let release = Release::new(&expected, &Anchor::current(&root)?, (Duration::ZERO, true, None));
        let target = Target::authorized(&release, identity(&parent)?, FileMark::capture(&file)?);
        Ok(Self { parent, path, target })
    }

    pub(super) fn prepared(&self, journal: &Journal) -> io::Result<(Isolation<'_>, Record)> {
        // 用与生产相同的跨目录顺序，只有原卷隔离名和配置记录都已存在才返回。
        let isolated = Isolation::reserve(&self.parent)?;
        let record = Record { version: 1, target: self.target.clone(), isolation: isolated.identity()?, state: State::Prepared };
        journal.save(isolated.token(), &record)?;
        Ok((isolated, record))
    }

    pub(super) fn contains_original(&self) -> io::Result<()> {
        // 检查原文件身份而非仅同名存在。改名会改变 ctime，其他字段必须一致。
        let name = self.path.file_name().unwrap();
        let leaf = crate::server::filesystem::leaf_mark(&self.parent, name)?;
        assert!(leaf.is_some_and(|leaf| self.target.stamp.after_rename(&leaf)));
        let body = fs::read(&self.path)?;
        assert_eq!(body, b"original data");
        Ok(())
    }
}

fn scoped(name: &str, run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    // 只由匹配到的测试子进程设置 HOME。真实用户配置不会参与读取或恢复。
    let name = format!("{}::{name}", module_path!());
    in_test_home(name.trim_start_matches("ssmt4_linux::"), run)
}

#[test]
fn no_journal_does_not_allocate_and_prepared_is_idempotent() -> io::Result<()> {
    scoped("no_journal_does_not_allocate_and_prepared_is_idempotent", before_move)
}

fn before_move() -> io::Result<()> {
    let fx = Fixture::new(false)?;
    let records = UserDirs::current()?.config_dir().join("cache-release");
    // 从未开始清理的旧安装上，恢复检查本身也不能留下一个日志目录。
    assert!(recover_interrupted()?.issues.is_empty());
    assert!(!records.exists());
    let journal = Journal::current(true)?.expect("事务日志目录");
    let (isolated, saved) = fx.prepared(&journal)?;
    assert_eq!(saved.state, State::Prepared);
    // 同号无法覆盖，且目录租约在关闭前禁止另一宿主尝试重放。
    let token = isolated.token();
    assert_eq!(journal.save(token, &saved).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(journal.load(token)?, Some(saved));
    assert_eq!(recover_interrupted().err().unwrap().kind(), io::ErrorKind::WouldBlock);
    drop(journal);
    // 原名从未移动。重启只删除空隔离和登记，第二次不再报告任何恢复。
    let report = recover_interrupted()?;
    assert_eq!((report.restored, report.completed), (0, 0));
    assert!(report.issues.is_empty());
    fx.contains_original()?;
    assert!(recover_interrupted()?.issues.is_empty());
    // 仅移除事务产生的日志，原配置根仍存在。
    assert_eq!(fs::read_dir(records)?.count(), 0);
    Ok(())
}

#[test]
fn interrupted_move_preserves_conflict_then_restores_the_original() -> io::Result<()> {
    scoped("interrupted_move_preserves_conflict_then_restores_the_original", collision)
}

fn collision() -> io::Result<()> {
    let fx = Fixture::new(false)?;
    let journal = Journal::current(true)?.expect("事务日志目录");
    let (isolated, _) = fx.prepared(&journal)?;
    let token = isolated.token().to_owned();
    let name = fx.path.file_name().unwrap();
    isolated.take(name)?;
    drop(journal);
    // 模拟进程在改名后立即退出。此时写入原名的是一个新对象，不可覆盖。
    File::create_new(&fx.path)?.write_all(b"replacement")?;
    let blocked = recover_interrupted()?;
    assert_eq!(blocked.restored, 0);
    assert!(blocked.issues.iter().any(|reason| reason.contains("原名已被占用")));
    let body = fs::read(&fx.path)?;
    assert_eq!(body, b"replacement");
    assert!(isolated.body()?.is_some());
    // 将冲突文件主动另存，下一轮应利用同一编号自然继续恢复。
    let foreign = fx.path.with_file_name("keep-replacement");
    let moved = fs::rename(&fx.path, &foreign);
    moved?;
    let restored = recover_interrupted()?;
    assert_eq!(restored.restored, 1);
    assert!(restored.issues.is_empty());
    fx.contains_original()?;
    // 重放消费日志前已完成恢复，不能按原文件之前的隔离名再尝试操作。
    assert!(Journal::current(false)?.expect("事务日志目录").load(&token)?.is_none());
    let remaining = fs::read(&foreign)?;
    // 两份独立文件都完好，重试绝不消费曾经阻挡归还的对象。
    assert_eq!(remaining, b"replacement");
    Ok(())
}

#[test]
fn completed_unlink_never_recreates_original() -> io::Result<()> {
    scoped("completed_unlink_never_recreates_original", || after_action(false))
}

#[test]
fn interrupted_rollback_recognizes_a_body_already_back_at_home() -> io::Result<()> {
    scoped("interrupted_rollback_recognizes_a_body_already_back_at_home", || after_action(true))
}

fn after_action(restoring: bool) -> io::Result<()> {
    let fx = Fixture::new(false)?;
    let journal = Journal::current(true)?.expect("事务日志目录");
    let (isolated, mut record) = fx.prepared(&journal)?;
    let name = fx.path.file_name().unwrap();
    isolated.take(name)?;
    let held = isolated.body()?.expect("刚固定的隔离物");
    // 两种动作都先完成同卷改名并固定原叶。重启时隔离为空，但持久阶段说明结束方式。
    record.state = if restoring { State::Restoring { leaf: held.clone() } } else { State::Isolated { leaf: held.clone() } };
    journal.save(isolated.token(), &record)?;
    // 执行真实动作，跳过最终出账齐备前的其他步骤，模拟该系统调用刚完成时退出。
    if restoring {
        isolated.restore(name)?;
    } else {
        isolated.discard(&held)?;
    }
    drop(journal);
    let report = recover_interrupted()?;
    let counts = if restoring { (1, 0) } else { (0, 1) };
    // 即使两个动作都留下空隔离，重放报告仍区分已经解除与已经恢复。
    assert_eq!((report.restored, report.completed), counts);
    assert!(report.issues.is_empty());
    // 归还的 inode 会留在原名，已解除的原文件不复生。两者都没有第二次完成统计。
    if restoring {
        fx.contains_original()?;
    } else {
        assert!(!fx.path.exists());
    }
    let again = recover_interrupted()?;
    // 旧事务同步后已消耗，重进不能重复统计同一个 inode。
    assert_eq!((again.restored, again.completed), (0, 0));
    Ok(())
}

#[test]
fn fails_if_original_stamp_changes_while_journal_is_written() -> io::Result<()> {
    scoped("fails_if_original_stamp_changes_while_journal_is_written", changes_before_move)
}

fn changes_before_move() -> io::Result<()> {
    let fx = Fixture::new(false)?;
    let attempted = transaction::unlink(fx.target, (&fx.parent, None), || {
        // 同一个 inode 在登记期间被改写。重新取它的当前属性不能当作新的预期值。
        let mut same = File::options().write(true).truncate(true).open(&fx.path)?;
        same.write_all(b"updated data and length")
    });
    // 模拟业务核对刚返回，但原名的数据在第一条改名指令之前已经变化。
    assert!(attempted.is_err());
    let content = fs::read(&fx.path)?;
    assert_eq!(content, b"updated data and length");
    assert!(recover_interrupted()?.issues.is_empty());
    Ok(())
}

#[test]
fn nonempty_directory_is_rolled_back_without_unlinking_children() -> io::Result<()> {
    scoped("nonempty_directory_is_rolled_back_without_unlinking_children", || {
        let fx = Fixture::new(true)?;
        let checked = transaction::unlink(fx.target, (&fx.parent, None), || Ok(()));
        // 内核只允许原子移除空目录。碰到子文件时同步无覆盖还原这一目录。
        assert_eq!(checked.expect_err("非空目录").kind(), io::ErrorKind::DirectoryNotEmpty);
        // 哨兵位于原目录以下，这里验证回退过程中没有递归消费其内容。
        assert!(fx.path.join(OsStr::new("keep")).is_file());
        assert!(recover_interrupted()?.issues.is_empty());
        Ok(())
    })
}
