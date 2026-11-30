//! 故障与屏障仅在测试编译时存在。子进程在真实持久化节点等待父进程发送 SIGKILL。

use super::super::manifest::PACKAGE;
use rustix::io::Errno;
use std::{cell::Cell, env, fs::File, io, path::PathBuf, thread};

// 控制变量只由显式启动的测试子进程接收。
pub(super) const ROOT: &str = "SSMT4_RESOURCE_TEST_ROOT";
pub(super) const POINT: &str = "SSMT4_RESOURCE_TEST_POINT";
pub(super) const REACHED: &str = "worker-reached";

pub(in crate::server::resource_updater) const RECORD_STAGED: &str = "record-staged";
pub(in crate::server::resource_updater) const INTENT: &str = "intent";
pub(in crate::server::resource_updater) const MANIFEST: &str = "manifest";
pub(in crate::server::resource_updater) const MANIFEST_PHASE: &str = "manifest-phase";
pub(in crate::server::resource_updater) const LEDGER: &str = "ledger";
pub(in crate::server::resource_updater) const LEDGER_PHASE: &str = "ledger-phase";
pub(super) const MANIFEST_STAGED: &str = "manifest-staged";
pub(super) const LEDGER_STAGED: &str = "ledger-staged";

thread_local! {
    // 同一测试二进制内的故障注入互不影响，真实写入代码只收到一次指定的错误。
    static FAIL: Cell<Option<(&'static str, Errno)>> = const { Cell::new(None) };
}

pub(in crate::server::resource_updater) fn fail_once(point: &'static str, error: Errno) {
    FAIL.set(Some((point, error)));
}

/// Disk 共享暂存实现，按活动路径区分清单和账本的同步窗口。
pub(in crate::server::resource_updater) fn staged(path: &str) -> io::Result<()> {
    let point = if path == PACKAGE { LEDGER_STAGED } else { MANIFEST_STAGED };
    hit(point)
}

pub(in crate::server::resource_updater) fn hit(point: &str) -> io::Result<()> {
    if let Some((_, error)) = FAIL.get().filter(|(expected, _)| *expected == point) {
        FAIL.set(None);
        return Err(error.into());
    }
    if env::var(POINT).as_deref() != Ok(point) {
        return Ok(());
    }
    let root = env::var_os(ROOT).map(PathBuf::from).ok_or_else(|| io::Error::other("资源发布测试子进程缺少临时根"))?;
    // 屏障只在对应的文件发布或同步已返回后建立。
    let _marker = File::create_new(root.join(REACHED))?;
    loop {
        thread::park();
    }
}
