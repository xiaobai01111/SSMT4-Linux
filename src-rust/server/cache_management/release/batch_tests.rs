//! 批量测试不读取实际用户目录，在同一临时卷上固定原文件和配置日志。

use super::{Journal, delete_batch, journal::State, recover_interrupted, tests::Fixture, transaction};
use crate::server::{cache_management::in_test_home, filesystem::Isolation};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::Path,
};

fn scoped(name: &str, run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    // 与旧式单叶事务夹具一样，通过子进程绑定独立 HOME。
    let name = format!("{}::{name}", module_path!());
    in_test_home(name.trim_start_matches("ssmt4_linux::"), run)
}

fn pair() -> io::Result<(Fixture, Fixture, Journal)> {
    let first = Fixture::new(false)?;
    // 两个候选共享父目录与配置卷，恢复结果仍按各自回执独立结算。
    let second = Fixture::named(false, OsStr::new("sibling"))?;
    Ok((first, second, Journal::writer()?))
}

#[test]
fn batch_preserves_replacement_and_finishes_unchanged_sibling() -> io::Result<()> {
    scoped("batch_preserves_replacement_and_finishes_unchanged_sibling", || {
        let (changed, sibling, journal) = pair()?;
        let kept = changed.path.with_extension("original");
        let original = File::open(&changed.path)?;
        let same = File::open(&sibling.path)?;
        // 候选已固定后改名并放入替代对象；只允许未改动的同批文件解绑。
        let () = fs::rename(&changed.path, &kept)?;
        let () = fs::write(&changed.path, b"replacement")?;
        let mut results = Vec::new();
        delete_batch(&journal, vec![(0, changed.target, original), (1, sibling.target, same)], &mut results)?;
        assert!(matches!(results.as_slice(), [(0, Err(_)), (1, Ok(true))]));
        assert!(!sibling.path.exists());
        let replacement = fs::read(&changed.path)?;
        let retired = fs::read(kept)?;
        assert_eq!(replacement, b"replacement");
        // 文件消失不够：成功和拒绝的候选均不能留下待处理的隔离登记。
        assert_eq!(retired, b"original data");
        assert!(journal.tokens()?.is_empty());
        Ok(())
    })
}

fn isolated(slot: &Isolation<'_>, path: &Path) -> io::Result<State> {
    slot.take(transaction::leaf(path)?)?;
    Ok(State::Isolated { leaf: slot.body()?.expect("移动后的文件") })
}

#[test]
fn recovery_replays_mixed_progress_in_one_durable_batch() -> io::Result<()> {
    scoped("recovery_replays_mixed_progress_in_one_durable_batch", || {
        let (first, second, journal) = pair()?;
        let (left, mut left_record) = first.prepared(&journal)?;
        let (right, mut right_record) = second.prepared(&journal)?;
        left_record.state = isolated(&left, &first.path)?;
        right_record.state = isolated(&right, &second.path)?;
        // 原有日志格式必须同时读取两条批量发布的记录。
        journal.save_batch(&first.parent, [(left.token(), &left_record), (right.token(), &right_record)].into_iter())?;
        let State::Isolated { leaf } = &left_record.state else { unreachable!() };
        left.discard(leaf)?;
        left.sync()?;
        // 同一批第一次解绑落盘后中断，第二个原 inode 必须归还。
        drop(journal);
        let recovered = recover_interrupted()?;
        assert!(recovered.issues.is_empty(), "{:?}", recovered.issues);
        assert_eq!((recovered.completed, recovered.restored), (1, 1));
        assert!(!first.path.exists());
        second.contains_original()?;
        Ok(())
    })
}
