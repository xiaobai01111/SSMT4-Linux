//! 一个 Process 独占一个子进程组，组长负责正常关停自己的工作进程。

use super::window_signal;
use rustix::io::{Errno, retry_on_intr};
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, WaitOptions, kill_process, kill_process_group, set_child_subreaper, waitid, waitpgid,
};
use ssmt4_linux::logging::{Event, Level, Logger};
use std::io;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(25);
// 给窗口卸载、IPC 回执和框架自身的关闭钩子留出时间。
const GRACE: Duration = Duration::from_secs(6);

pub(super) fn adopt_descendants() -> io::Result<()> {
    // 组长意外结束后，由本宿主接收需要 wait 的后代，包括此前由 zygote 创建的进程。
    set_child_subreaper(Some(Pid::INIT))?;
    Ok(())
}

pub(super) struct Process<'a> {
    child: Child,
    program: String,
    logger: &'a Logger,
    window: Option<UnixStream>,
    // 一旦 wait 回收了组长便只使用缓存状态，不能再向这个数字 PID 发送信号。
    status: Option<ExitStatus>,
}

impl<'a> Process<'a> {
    pub(super) fn start(mut command: Command, logger: &'a Logger) -> io::Result<Self> {
        let program = command.get_program().to_string_lossy().into_owned();
        command.process_group(0);
        ssmt4_linux::stop_with_parent(&mut command);
        let child = command.spawn().map_err(|e| io::Error::new(e.kind(), format!("无法启动 {program}：{e}")))?;
        // 只记程序与 PID，不记录参数和环境变量中的用户数据。
        let started = Event::new(Level::Debug, ("desktop", "child_started"), &format!("已启动 {program}（PID {}）", child.id()));
        let _ = logger.rust(started);
        Ok(Self { child, program, logger, window: None, status: None })
    }

    pub(super) fn attach_window(&mut self, socket: UnixStream) {
        self.window = Some(socket);
    }

    pub(super) fn poll_exit(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        let group = Pid::from_child(&self.child);
        if !exited(group)? {
            return Ok(None);
        }
        // WNOWAIT 保留组长 PID 到最后一次组信号为止，防止误发给后来启动的应用。
        self.reap(group).map(Some)
    }

    fn reap(&mut self, group: Pid) -> io::Result<ExitStatus> {
        // 组长已经结束退出钩子。仅剩的辅助进程先收到 TERM，有短暂的独立清理时间。
        signal(kill_process_group(group, Signal::TERM))?;
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && live_orphan(group) {
            thread::sleep(POLL);
        }
        // 组长仍在 wait 表中，最后收走失去父进程且未响应的组成员。
        signal(kill_process_group(group, Signal::KILL))?;
        let status = self.child.wait()?;
        self.status = Some(status);
        reap_orphans(group)?;
        Ok(status)
    }

    pub(super) fn finish(&mut self, result: io::Result<()>) -> io::Result<()> {
        let cleanup = self.stop();
        // 两个错误同时出现时，调用方仍得到最先的生命周期错误，次要回收失败也留痕。
        if result.is_err()
            && let Err(error) = &cleanup
        {
            self.report(error);
        }
        result.and(cleanup)
    }

    fn stop(&mut self) -> io::Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        let group = Pid::from_child(&self.child);
        // 窗口自己协调页面封存；不要用 TERM 让 Chromium 抢先拆除渲染器。
        if let Some(window) = &self.window {
            if let Err(error) = window_signal::request_close(window) {
                self.report(&error);
            }
        } else {
            signal(kill_process(group, Signal::TERM))?;
        }
        let deadline = Instant::now() + GRACE;
        while Instant::now() < deadline {
            if let Some(status) = self.poll_exit()? {
                return self.stopped_status(status);
            }
            thread::sleep(POLL);
        }
        // 无响应才强制结束。先留下采取恢复措施的原因，最终退出仍按失败处理。
        let _ = self.logger.rust(Event::new(
            Level::Warning,
            ("desktop", "child_unresponsive"),
            &format!("{} 未在宽限期内退出，将强制回收", self.program),
        ));
        signal(kill_process_group(group, Signal::KILL))?;
        retry_on_intr(|| waitid(WaitId::Pid(group), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT))?;
        self.reap(group)?;
        Err(io::Error::new(io::ErrorKind::TimedOut, format!("{} 未响应退出请求，已强制回收进程组", self.program)))
    }

    fn stopped_status(&self, status: ExitStatus) -> io::Result<()> {
        // 无窗口套接字的服务在安装 TERM 处理器前可按内核默认动作退出。
        if status.success() || (self.window.is_none() && status.signal() == Some(libc::SIGTERM)) {
            return Ok(());
        }
        Err(io::Error::other(format!("{} 关闭时异常退出（{status}）", self.program)))
    }

    fn report(&self, error: &io::Error) {
        let message = format!("回收桌面子进程 {} 失败", self.program);
        let entry = Event::new(Level::Error, ("desktop", "child_stop"), &message).with_error("CHILD_STOP", error);
        let _delivered = self.logger.rust(entry);
    }
}

impl Drop for Process<'_> {
    fn drop(&mut self) {
        // 正常路径显式返回清理结果。提前返回或 Rust 展开栈时仍会回收自己启动的进程。
        if let Err(error) = self.stop() {
            self.report(&error);
        }
    }
}

fn signal(result: rustix::io::Result<()>) -> io::Result<()> {
    match result {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn exited(pid: Pid) -> io::Result<bool> {
    // 非阻塞观察且保留退出状态，直到组清理完成才交给 Child::wait。
    let flags = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    Ok(retry_on_intr(|| waitid(WaitId::Pid(pid), flags))?.is_some())
}

fn live_orphan(group: Pid) -> bool {
    // procfs 只用于在组内已无人时缩短等待。不可读时仍给余下工作进程完整的宽限期。
    let Ok(list) = std::fs::read_to_string("/proc/thread-self/children") else {
        return true;
    };
    let mut children = list.split_whitespace().filter_map(|raw| {
        let id = raw.parse().ok()?;
        Pid::from_raw(id)
    });
    children.any(|pid| pid != group && rustix::process::getpgid(Some(pid)) == Ok(group) && !exited(pid).unwrap_or(false))
}

fn reap_orphans(group: Pid) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let wait = || waitpgid(group, WaitOptions::NOHANG);
    // 只等待此进程组的子代，不会抢走下载探测或另一个托管进程的退出状态。
    while Instant::now() < deadline {
        let child = match retry_on_intr(wait) {
            Err(Errno::CHILD) => return Ok(()),
            result => result?,
        };
        if child.is_none() {
            // 仍在退出的子进程尚无可取的状态，避免空转占用一个核心。
            thread::sleep(POLL);
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "等待残留子进程退出超时"))
}
