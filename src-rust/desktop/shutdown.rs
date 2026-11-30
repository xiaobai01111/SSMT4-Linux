//! 在打开会话日志和初始化数据库之前安装信号处理器，归档完成后再解除注册。

use signal_hook::{
    SigId,
    consts::signal::{SIGHUP, SIGINT, SIGTERM},
    low_level,
};
use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI32, Ordering},
};

#[derive(Default)]
pub(crate) struct Shutdown {
    // 0 表示无请求。重复 Ctrl+C 或交错到达的信号不会重入关闭流程。
    first: Arc<AtomicI32>,
    restart: AtomicBool,
    registrations: Vec<SigId>,
}

impl Shutdown {
    pub(crate) fn install() -> io::Result<Self> {
        let mut shutdown = Self::default();
        for number in [SIGHUP, SIGINT, SIGTERM] {
            let first = Arc::clone(&shutdown.first);
            // SAFETY: 信号回调仅操作无锁原子整数，保留首次请求，不在中断上下文中清理资源。
            let registration = unsafe {
                low_level::register(number, move || {
                    let _first = first.compare_exchange(0, number, Ordering::SeqCst, Ordering::Relaxed);
                })?
            };
            shutdown.registrations.push(registration);
        }
        Ok(shutdown)
    }

    pub(super) fn requested(&self) -> bool {
        // 开发端口就绪之前也轮询此状态，可以取消尚未建窗的启动过程。
        self.first.load(Ordering::Relaxed) != 0
    }

    // 仅成功退出的窗口可通过本次会话的私有文件请求重启，终端信号始终优先。
    pub(super) fn request_restart(&self) {
        self.restart.store(true, Ordering::Relaxed);
    }

    pub(crate) fn take_restart(&self) -> bool {
        self.restart.swap(false, Ordering::Relaxed) && !self.requested()
    }

    pub(crate) fn closed_message(&self) -> &'static str {
        // 只有下载服务和日志生产者均已收尾，入口才会使用这条成功记录。
        match self.first.load(Ordering::Relaxed) {
            SIGINT => "应用会话已关闭（SIGINT）",
            SIGTERM => "应用会话已关闭（SIGTERM）",
            SIGHUP => "应用会话已关闭（SIGHUP）",
            _ => "应用会话已关闭",
        }
    }
}

impl Drop for Shutdown {
    fn drop(&mut self) {
        // 安装中途失败时也要撤销此前成功的注册。
        for registration in self.registrations.drain(..) {
            low_level::unregister(registration);
        }
    }
}
