//! 正常测试进程只启动一个精确匹配的入口；子进程直接使用正式发布和恢复函数。

use super::*;
use rustix::fs::{FlockOperation, flock};
use std::{
    env,
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const WORKER_TEST: &str = "server::resource_updater::recovery::tests::worker::resource_worker";
// 设置 TARGET 表示写入，缺少该变量时由子进程走读取及过期候选的路径。
const TARGET: &str = "SSMT4_RESOURCE_TEST_TARGET";
const WAITING: &str = "worker-waiting";

#[test]
fn resource_worker() -> io::Result<()> {
    // 不带测试根直接运行此入口时无需创建任何内容。
    let Some(root) = env::var_os(probe::ROOT).map(PathBuf::from) else {
        return Ok(());
    };
    if env::var_os(TARGET).is_none() {
        return contend(&root);
    }
    let path = env::var(TARGET).map_err(io::Error::other)?;
    let mut store = open_at(&root)?;
    // 使用待更新的实际路径，索引和普通子清单可复用同一个进程入口。
    let bytes = candidate(&path, NEW_VERSION)?;
    journal::publish(&mut store, &path, (&bytes, NEW_VERSION))
}

fn contend(root: &Path) -> io::Result<()> {
    let file = open_existing(&root.join(ACTIVE))?;
    // 先证明真实内核锁已被其他进程占用，再等待同一锁下的正式读取与写入。
    let held = flock(&file, FlockOperation::NonBlockingLockExclusive);
    assert_eq!(held, Err(rustix::io::Errno::WOULDBLOCK));
    let _marker = File::create_new(root.join(WAITING))?;
    // 从正式读取入口取得索引和账本一致的结果后才检查早先选中的旧候选。
    let mut store = open_at(root)?;
    let current = store.contents(PROTON)?;
    assert_eq!(current, candidate(PROTON, NEW_VERSION)?);
    let stale = candidate(PROTON, Legacy(2))?;
    journal::publish(&mut store, PROTON, (&stale, Legacy(2)))?;
    assert_eq!(store.contents(PROTON)?, current);
    Ok(())
}

fn command(root: &Path) -> io::Result<Command> {
    let mut command = Command::new(env::current_exe()?);
    // 精确筛选避免运行其他测试。继承标准错误以保留子进程失败的上下文。
    command.args(["--exact", WORKER_TEST, "--nocapture"]).env(probe::ROOT, root).stdout(Stdio::null());
    Ok(command)
}

pub(super) fn interrupt_at(root: &Path, target: &str, point: &str) -> io::Result<Process> {
    // 等到阶段屏障才将句柄交给父测试；过早退出不算模拟成功。
    let child = command(root)?.env(TARGET, target).env(probe::POINT, point).spawn()?;
    let mut process = Process(child);
    process.reaches(&root.join(probe::REACHED))?;
    Ok(process)
}

pub(super) fn waiting_at(root: &Path) -> io::Result<Process> {
    let child = command(root)?.spawn()?;
    let mut process = Process(child);
    process.reaches(&root.join(WAITING))?;
    Ok(process)
}

pub(super) struct Process(Child);

impl Process {
    fn reaches(&mut self, marker: &Path) -> io::Result<()> {
        // 屏障文件由子进程独占创建，运行状态只作为等待出错的依据。
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marker.try_exists()? {
            if self.0.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(io::Error::other("子进程未到达资源发布测试屏障"));
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    pub(super) fn kill(mut self) -> io::Result<()> {
        // Child::kill 在 Linux 发 SIGKILL，等待信号状态排除析构执行的可能。
        self.0.kill()?;
        let status = self.0.wait()?;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        Ok(())
    }

    pub(super) fn completed(mut self) -> io::Result<()> {
        // 等待者出错或未拿到锁也要回收，不能令整个测试套件永远阻塞。
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(status) = self.0.try_wait()? {
                assert!(status.success(), "等待资源锁的测试进程执行失败：{status}");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(io::Error::other("等待资源锁的测试进程没有结束"))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // 父测试中途断言失败也终止挂起进程，其目录锁随内核清理释放。
        let _killed = self.0.kill();
        let _reaped = self.0.wait();
    }
}
