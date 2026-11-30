//! 移动活动树不能同时移走待恢复的缓存意图或持久初始化标志。

use super::*;
use crate::server::resource_updater::Access;
use rustix::io::Errno;

// 重开连接与目录锁，按真实启动顺序读回上一进程留下的阶段。
fn reopen_tree(parent: &Path) -> io::Result<Access> {
    let disk = locked(parent)?;
    let db = Database::open_at(&parent.join(DB)).map_err(io::Error::other)?;
    Store::access_parts(disk, db, &parent.join("unused-bundle"))
}

#[test]
fn retains_interrupted_publication_until_the_original_tree_returns() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let parent = temp.path();
    let root = parent.join(ACTIVE);
    fs::create_dir(&root)?;
    let mut store = open_at(parent)?;
    let bytes = candidate(PROTON, NEW_VERSION)?;
    // 已经替换子清单、尚未替换账本，两者不一致恰好可由原意图解释。
    probe::fail_once(probe::LEDGER_STAGED, Errno::NOSPC);
    let failed = journal::publish(&mut store, PROTON, (&bytes, NEW_VERSION));
    assert_eq!(failed.unwrap_err().raw_os_error(), Some(libc::ENOSPC));
    drop(store);
    let saved = parent.join("saved");
    let detached = fs::rename(&root, &saved);
    detached.map_err(|e| io::Error::new(e.kind(), format!("移走未结清的资源目录：{e}")))?;
    fs::create_dir(&root)?;
    assert!(matches!(reopen_tree(parent)?, Access::Missing(..)));
    assert_eq!(log_phase(parent)?, Some(journal::Phase::Manifest));
    assert!(fs::read_dir(&root)?.next().is_none());
    // 放回同一套文件后由普通访问重检，旧日志既没有丢掉，也没有被写入空目录。
    let restored = fs::rename(saved, root);
    restored.map_err(|e| io::Error::new(e.kind(), format!("放回原有资源目录：{e}")))?;
    let reopened = reopen_tree(parent)?.ready()?;
    assert_eq!(reopened.contents(PROTON)?, bytes);
    assert_eq!(log_phase(parent)?, None);
    Ok(())
}
