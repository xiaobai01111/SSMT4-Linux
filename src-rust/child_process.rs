//! 桌面进程和资源助手只在创建它们的宿主仍然存活时运行。

use rustix::{
    io::Errno,
    process::{Pid, Signal, getpid, getppid, set_parent_process_death_signal},
};
use std::{io, os::unix::process::CommandExt, process::Command};

/// 父进程即使被强制终止，也不能留下仍向暂存目录写数据的解包器。
pub fn stop_with_parent(command: &mut Command) {
    let parent = getpid();
    // SAFETY: fork 到 exec 之间只调用 Linux 系统调用，错误路径不分配内存、不获取锁。
    unsafe {
        command.pre_exec(move || tie_to_parent(parent));
    }
}

fn tie_to_parent(parent: Pid) -> io::Result<()> {
    // SAFETY: 子进程在 exec 之前恢复 TERM 默认动作，避免继承宿主的捕获器吞掉父进程死亡通知。
    if unsafe { libc::signal(libc::SIGTERM, libc::SIG_DFL) } == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    set_parent_process_death_signal(Some(Signal::TERM))?;
    // 注册过程中宿主可能已经退出。只有父 PID 仍匹配时才允许启动程序。
    if getppid() != Some(parent) {
        return Err(Errno::CANCELED.into());
    }
    Ok(())
}
