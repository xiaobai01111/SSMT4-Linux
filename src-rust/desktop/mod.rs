//! 桌面会话拥有 Electron、开发服务器和原生下载服务。网页开发模式直接交给 Nuxt CLI。

pub(crate) mod metadata;
use metadata::Round;
mod process;
mod shutdown;

use crate::desktop_output::ChildOutput;
use process::Process;
pub(super) use shutdown::Shutdown;
use ssmt4_linux::logging::{Event, Level, Logger};
use std::ffi::OsString;
use std::io::{self, BufReader};
use std::net::Shutdown as SocketShutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const POLL: Duration = Duration::from_millis(100);

fn nuxt() -> Command {
    // 由 pnpm 锁文件选择 Nuxt 版本，避免误用 PATH 中的全局 CLI。
    let mut command = Command::new("node");
    command.args(["node_modules/nuxt/bin/nuxt.mjs", "dev"]);
    command
}

/// 独立浏览器开发保留 Nuxt 参数和原有信号处理。
pub(super) fn web_dev(args: impl IntoIterator<Item = OsString>) -> io::Error {
    let error = nuxt().args(args).exec();
    io::Error::new(error.kind(), format!("无法运行 Nuxt CLI：{error}"))
}

/// 就绪文件位于本次启动独有的临时目录。端口只能来自实际监听的子进程。
struct DevServer<'a> {
    process: Process<'a>,
    directory: TempDir,
}

impl<'a> DevServer<'a> {
    fn run(stop: &Shutdown, logger: &'a Logger, context: (&Round, Option<&Path>)) -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        // 自有服务器禁止接管其他 Nuxt 实例，配置热更新仍由本进程处理。
        let mut command = nuxt();
        command
            .args(["--host", "127.0.0.1", "--no-fork", "--no-tui", "--no-takeover"])
            .stdin(Stdio::null())
            .env("SSMT4_DEV_READY", directory.path().join("port"));
        // 捕获从启动横幅到退出的全部输出，端口仍以原子通知为准。
        ChildOutput::new("nuxt", logger).capture(command, |command| {
            let process = Process::start(command, logger)?;
            let mut dev = Self { process, directory };
            let result = desktop_session(Some(&mut dev), (stop, logger), context);
            // 窗口和日志接收线程已结束，此时关闭开发服务器不会打断页面卸载。
            dev.process.finish(result)
        })
    }

    fn check(&mut self) -> io::Result<()> {
        // 即便 Nuxt 返回零，窗口仍在运行时失去开发服务器也意味着本次会话失败。
        match self.process.poll_exit()? {
            Some(status) => Err(io::Error::other(format!("Nuxt 已提前退出（{status}）"))),
            None => Ok(()),
        }
    }

    fn port(&mut self, stop: &Shutdown) -> io::Result<Option<u16>> {
        let file = self.directory.path().join("port");
        let deadline = Instant::now() + Duration::from_secs(120);
        while !stop.requested() {
            // 编译出错或监听失败时应马上反馈；等待期间 Ctrl+C 也能取消启动。
            self.check()?;
            if let Some(port) = reported_port(&file)? {
                return Ok(Some(port));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "等待 Nuxt 监听端口超时"));
            }
            thread::sleep(POLL);
        }
        Ok(None)
    }
}

/// 文件由 Nuxt 原子替换，缺失表示仍在启动；无效内容应报错以免连接到其他服务。
fn reported_port(file: &Path) -> io::Result<Option<u16>> {
    let text = match std::fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let port = text.parse::<std::num::NonZeroU16>().map_err(io::Error::other)?;
    Ok(Some(u16::from(port)))
}

fn electron_command((round, proton): (&Round, Option<&Path>)) -> io::Result<Command> {
    // Chromium 在主脚本执行前就会定位档案，必须在派生进程前传入路径。
    let mut profile_arg = OsString::from("--user-data-dir=");
    profile_arg.push(&round.hello.profile);
    let electron = match std::env::var_os("SSMT4_ELECTRON") {
        Some(path) if Path::new(&path).is_absolute() => path,
        None if std::env::var_os("SSMT4_INSTALLED_LAUNCHER").is_none() => OsString::from("electron"),
        _ => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "SSMT4_ELECTRON 必须指定绝对路径"));
        }
    };
    let mut command = Command::new(electron);
    command
        .arg(profile_arg)
        .arg(".")
        .env("SSMT4_HOST_BINARY", std::env::current_exe()?)
        .env("SSMT4_METADATA_HANDSHAKE", serde_json::to_string(&round.hello)?)
        .env("SSMT4_METADATA_SESSION", &round.hello.session_id)
        .env("SSMT4_METADATA_MODE", round.hello.mode)
        .env("SSMT4_METADATA_PROFILE", &round.hello.profile)
        .env("SSMT4_METADATA_CLOSED_FILE", round.closed_file())
        .env_remove(ssmt4_linux::proton::SOCKET)
        .env_remove(ssmt4_linux::RESOURCE_ENV)
        .env_remove("SSMT4_DESKTOP_PORT")
        .env_remove("ELECTRON_RUN_AS_NODE");
    if let Some(socket) = proton {
        command.env(ssmt4_linux::proton::SOCKET, socket);
    }
    Ok(command)
}

/// 开发模式只交给 Electron 已确认的端口，静态模式使用应用内的文件入口。
fn desktop_session(
    mut server: Option<&mut DevServer<'_>>,
    session: (&Shutdown, &Logger),
    context: (&Round, Option<&Path>),
) -> io::Result<()> {
    let (stop, logger) = session;
    let mut command = electron_command(context)?;
    // 终端可能在加载恢复记录或等待监听期间中断，此时无需再创建窗口。
    if !window_ready(server.as_deref_mut(), stop, &mut command)? {
        return Ok(());
    }
    // 每次启动独享一个请求路径，普通关窗和其他窗口无法沿用前次重启请求。
    let session = tempfile::tempdir()?;
    let restart = session.path().join("restart");
    command.env("SSMT4_RESTART_FILE", &restart);
    let host = window_log_channel(&mut command, context.0.recovery())?;
    ChildOutput::new("electron", logger).capture(command, |command| {
        // start 消费命令并关闭父进程中的继承端，关窗后两条日志通道均可排空。
        let mut window = Process::start(command, logger)?;
        // 监督回调拥有窗口；即使展开栈也会先回收它，日志线程才会等待 EOF。
        let watch = move || {
            let result = watch_window(&mut window, server, stop);
            // Electron 的退出钩子需要日志回执，必须在关闭宿主套接字前等待主进程。
            window.finish(result)?;
            Ok(stop.requested())
        };
        match host {
            Some(stream) => receive_while(stream, logger, watch),
            None => watch().map(drop),
        }
    })?;
    if restart.try_exists()? {
        stop.request_restart();
    }
    Ok(())
}

fn window_ready(server: Option<&mut DevServer<'_>>, stop: &Shutdown, command: &mut Command) -> io::Result<bool> {
    if let Some(dev) = server {
        let Some(port) = dev.port(stop)? else {
            return Ok(false);
        };
        command.env("SSMT4_DESKTOP_PORT", port.to_string());
        if let Some(root) = ssmt4_linux::development_resources() {
            command.env(ssmt4_linux::RESOURCE_ENV, root);
        }
    }
    Ok(!stop.requested())
}

// 受限窗口不启动日志客户端；向无人读取的套接字发送握手会把正常重启误判为断管。
fn window_log_channel(command: &mut Command, recovery: bool) -> io::Result<Option<UnixStream>> {
    if recovery {
        command.stdin(Stdio::null()).env_remove("SSMT4_LOG_SOCKET");
        return Ok(None);
    }
    let (host, peer) = UnixStream::pair()?;
    command.stdin(Stdio::from(OwnedFd::from(peer))).env("SSMT4_LOG_SOCKET", "stdin");
    Ok(Some(host))
}

// 独立管道用于有回执的页面事件，Chromium 原生诊断可以同时从 stderr 到达。
fn receive_while(host: UnixStream, logger: &Logger, watch: impl FnOnce() -> io::Result<bool>) -> io::Result<()> {
    let reader = host.try_clone()?;
    thread::scope(|scope| {
        let drain = scope.spawn(|| receive_logs(logger, reader));
        let watched = watch();
        // 不受意外继承描述符的后代进程牵制，已回执的帧都已写入。
        let stopped = host.shutdown(SocketShutdown::Read);
        let drained = drain.join().map_err(|_| io::Error::other("日志接收线程意外退出"))?;
        let interrupted = watched?;
        // 启动早期收到信号时，Electron 可能还没读握手就退出。截断帧和写盘错误仍要上报。
        finish_transport(interrupted, stopped)?;
        finish_transport(interrupted, drained)
    })
}

fn finish_transport(interrupted: bool, result: io::Result<()>) -> io::Result<()> {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, NotConnected};
    match result {
        Err(error) if interrupted && matches!(error.kind(), BrokenPipe | ConnectionReset | NotConnected) => Ok(()),
        other => other,
    }
}

fn receive_logs(logger: &Logger, stream: UnixStream) -> io::Result<()> {
    let result = logger.serve(BufReader::new(&stream), &stream);
    // Electron 正常关闭时先结束写端，收到此 EOF 后才退出主进程。
    let ended = stream.shutdown(SocketShutdown::Write);
    result.and(ended)
}

fn watch_window(window: &mut Process<'_>, mut server: Option<&mut DevServer<'_>>, stop: &Shutdown) -> io::Result<()> {
    // 关窗结束整个会话；开发服务异常退出时同样回收窗口。
    while !stop.requested() {
        if let Some(status) = window.poll_exit()? {
            return window_result(status);
        }
        if let Some(dev) = &mut server {
            dev.check()?;
        }
        thread::sleep(POLL);
    }
    Ok(())
}

fn window_result(status: ExitStatus) -> io::Result<()> {
    // 正常关窗应让开发命令成功，Chromium 启动失败或异常结束要传回终端。
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("Electron 已退出（{status}）"))) }
}

/// 关窗和终端中断都先回收子进程，再让下载服务持久化并归还数据库锁。
pub(super) fn run(develop: bool, session: (&Shutdown, &Logger), round: &Round) -> io::Result<()> {
    let (stop, logger) = session;
    if stop.requested() {
        return Ok(());
    }
    // 孤儿后代交还宿主，各进程组由各自的 Process 收割。
    process::adopt_descendants()?;
    let launch = |socket: Option<&Path>| {
        if develop { DevServer::run(stop, logger, (round, socket)) } else { desktop_session(None, session, (round, socket)) }
    };
    if round.recovery() {
        // 受限窗口不启动下载服务、安装套接字或业务初始化。
        return launch(None);
    }
    ssmt4_linux::with_download_service(|manager| {
        let event = Event::new(Level::Info, ("download", "service_ready"), "原生下载服务已就绪");
        let _delivered = logger.rust(event);
        // 静态桌面只需捕获 Electron。开发会话还要等 Nuxt 的退出诊断全部交付。
        ssmt4_linux::proton::with_install_socket(manager, |socket| launch(Some(socket)))
    })
    .map_err(io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 夹具写入失败须标明通知文件，便于区分测试准备失败和宿主解析失败。
    fn report(file: &Path, text: &str) -> io::Result<()> {
        let written = std::fs::write(file, text);
        written.map_err(|e| io::Error::new(e.kind(), format!("写入测试文件 {}：{e}", file.display())))
    }

    /// 初次等待、有效端口和损坏的通知必须可区分，避免连接到零端口或别的站点。
    #[test]
    fn reads_only_a_valid_reported_port() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join("port");
        assert_eq!(reported_port(&file)?, None);
        for text in ["0", "65536", "localhost"] {
            report(&file, text)?;
            assert!(reported_port(&file).is_err());
        }
        report(&file, "41236")?;
        assert_eq!(reported_port(&file)?, Some(41236));
        Ok(())
    }

    /// 退出的服务器即使留下有效端口，宿主也必须报告失败。
    #[test]
    fn refuses_the_port_of_an_exited_child() -> io::Result<()> {
        let logger = Logger::terminal(Default::default());
        let mut server = DevServer { process: Process::start(Command::new("true"), &logger)?, directory: tempfile::tempdir()? };
        report(&server.directory.path().join("port"), "41236")?;
        while server.process.poll_exit()?.is_none() {
            thread::sleep(POLL);
        }
        let error = server.port(&Shutdown::default()).unwrap_err();
        assert!(error.to_string().contains("Nuxt 已提前退出"));
        Ok(())
    }
}
