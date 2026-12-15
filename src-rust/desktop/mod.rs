//! 桌面会话拥有 Electron、开发服务器和原生下载服务。网页开发模式直接交给 Nuxt CLI。

pub(crate) mod business;
pub(crate) mod metadata;
use metadata::Round;
mod output;
mod process;
mod shutdown;
pub(crate) mod startup;
pub(crate) mod window_signal;

use output::ChildOutput;
use process::Process;
pub(super) use shutdown::Shutdown;
use ssmt4_linux::logging::{Event, Level, Logger};
use std::ffi::OsString;
use std::io::{self, BufReader};
use std::net::Shutdown as SocketShutdown;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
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
    fn run(stop: &Shutdown, logger: &'a Logger, context: (&Round, Option<&Path>, Option<&str>)) -> io::Result<()> {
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

fn window_runtime() -> io::Result<OsString> {
    Ok(match std::env::var_os("SSMT4_ELECTRON") {
        Some(path) if Path::new(&path).is_absolute() => path,
        None if std::env::var_os("SSMT4_INSTALLED_LAUNCHER").is_none() => ssmt4_linux::system_electron(Path::new(".")),
        _ => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "SSMT4_ELECTRON 必须指定绝对路径"));
        }
    })
}

fn electron_command(
    (round, downloads, selection): (&Round, Option<&Path>, Option<&str>),
    runtime: &std::ffi::OsStr,
) -> io::Result<(Command, UnixStream)> {
    let mut profile_arg = OsString::from("--user-data-dir=");
    profile_arg.push(&round.hello.profile);
    let mut command = Command::new(runtime);
    let control = window_signal::arrange(&mut command)?;
    // 派生进程只能使用本轮交付的档案、回执和资源，不能继承旧会话的标识。
    command
        .arg(profile_arg)
        .arg(".")
        .env("SSMT4_HOST_BINARY", std::env::current_exe()?)
        .env_remove(ssmt4_linux::RUNTIME_SELECTION_ENV)
        .env_remove(ssmt4_linux::LEGACY_RUNTIME_SELECTION_ENV)
        .env("SSMT4_METADATA_HANDSHAKE", serde_json::to_string(&round.hello)?)
        .env("SSMT4_METADATA_SESSION", &round.hello.session_id)
        .env("SSMT4_METADATA_MODE", round.hello.mode)
        .env("SSMT4_METADATA_PROFILE", &round.hello.profile)
        .env_remove(ssmt4_linux::proton::SOCKET)
        .env_remove(ssmt4_linux::proton::LEGACY_SOCKET)
        .env_remove(ssmt4_linux::RESOURCE_ENV)
        .env_remove("SSMT4_DESKTOP_PORT")
        .env_remove("ELECTRON_RUN_AS_NODE");
    if let Some(selection) = selection {
        command.env(ssmt4_linux::RUNTIME_SELECTION_ENV, selection);
    }
    if let Some(socket) = downloads {
        command.env(ssmt4_linux::proton::SOCKET, socket);
    }
    Ok((command, control))
}

/// 开发模式只交给 Electron 已确认的端口，静态模式使用应用内的文件入口。
fn desktop_session(
    mut server: Option<&mut DevServer<'_>>,
    session: (&Shutdown, &Logger),
    context: (&Round, Option<&Path>, Option<&str>),
) -> io::Result<()> {
    let (stop, logger) = session;
    let runtime = window_runtime()?;
    let (mut command, control) = electron_command(context, &runtime)?;
    let development_port = if let Some(dev) = server.as_deref_mut() {
        // 开发服务提前关闭时不创建窗口，监督者仍负责回收原有进程。
        let Some(port) = dev.port(stop)? else { return Ok(()) };
        command.env("SSMT4_DESKTOP_PORT", port.to_string());
        if let Some(root) = ssmt4_linux::development_resources() {
            command.env(ssmt4_linux::RESOURCE_ENV, root);
        }
        Some(port)
    } else {
        None
    };
    if stop.requested() {
        return Ok(());
    }
    // 窗口退出后读取同一连接的回执，不用文件路径传递重启权限。
    let receipt = control.try_clone()?;
    let (host, peer) = UnixStream::pair()?;
    // 日志读写套接字与关闭通知分开；日志 EOF 不能被解读为关窗请求。
    command.stdin(Stdio::from(OwnedFd::from(peer))).env("SSMT4_LOG_SOCKET", "stdin");
    let browser_session = context.0.hello.observe_browser.then_some(context.0.hello.session_id.as_str());
    let access = business::WindowAccess {
        profile: &context.0.hello.profile,
        port: development_port,
        database_ready: context.0.hello.database_ready,
        browser_session,
        runtime_selection: context.2,
    };
    business::with_service(access, |endpoint| {
        command.env("SSMT4_DESKTOP_BUSINESS", endpoint);
        run_window((command, control, host), server, (stop, logger))
    })?;
    // 完整回执需要窗口成功退出并归还连接。重启不会代替正常封存。
    let (restart, closed) = window_signal::completion(&receipt, &context.0.hello.session_id)?;
    if closed {
        context.0.acknowledge_close();
    }
    if restart {
        stop.request_restart();
    }
    Ok(())
}

// 三者同属一个窗口：命令继承子端，监督者分别持有控制端和日志端。
fn run_window(
    (command, control, host): (Command, UnixStream, UnixStream),
    server: Option<&mut DevServer<'_>>,
    (stop, logger): (&Shutdown, &Logger),
) -> io::Result<()> {
    ChildOutput::new("electron", logger).capture(command, |command| {
        // start 消费命令并关闭父进程中的继承端，关窗后两条日志通道均可排空。
        let mut window = Process::start(command, logger)?;
        window.attach_window(control);
        // 监督回调拥有窗口；即使展开栈也会先回收它，日志线程才会等待 EOF。
        let watch = move || {
            let result = watch_window(&mut window, server, stop);
            // Electron 的退出钩子需要日志回执，必须在关闭宿主套接字前等待主进程。
            window.finish(result)?;
            Ok(stop.requested())
        };
        // 捕获回调完成后才回收 stderr 线程，既不会截断关窗日志，也不会提前放锁。
        receive_while(host, logger, watch)
    })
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

pub(super) fn run_rescue(stop: &Shutdown, logger: &Logger, failures: Option<u32>) -> io::Result<()> {
    if stop.requested() {
        return Ok(());
    }
    process::adopt_descendants()?;
    let directory =
        tempfile::Builder::new().prefix("ssmt4-rescue-").permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in("/tmp")?;
    let profile = directory.path().join("profile");
    std::fs::create_dir(&profile)?;
    let token = uuid::Uuid::new_v4().to_string();
    let mut profile_arg = OsString::from("--user-data-dir=");
    profile_arg.push(&profile);
    let mut command = Command::new(window_runtime()?);
    let control = window_signal::arrange(&mut command)?;
    let receipt = control.try_clone()?;
    // 救援入口不派生 Nuxt、业务服务、下载或原生磁盘日志，也不交付任何原布局路径。
    command
        .args([profile_arg.as_os_str(), std::ffi::OsStr::new("electron/entry/startup-rescue.mjs")])
        .stdin(Stdio::null())
        .env("SSMT4_HOST_BINARY", std::env::current_exe()?)
        .env("SSMT4_STARTUP_RESCUE", serde_json::to_string(&(failures, ssmt4_linux::BUILD_ID, &profile, &token))?)
        .env_remove(ssmt4_linux::proton::SOCKET)
        .env_remove(ssmt4_linux::proton::LEGACY_SOCKET)
        .env_remove(ssmt4_linux::RESOURCE_ENV)
        .env_remove(ssmt4_linux::RUNTIME_SELECTION_ENV)
        .env_remove("SSMT4_DESKTOP_BUSINESS")
        .env_remove("SSMT4_DESKTOP_PORT")
        .env_remove("ELECTRON_RUN_AS_NODE");
    ChildOutput::new("electron", logger).capture(command, |command| {
        let mut window = Process::start(command, logger)?;
        window.attach_window(control);
        let watched = watch_window(&mut window, None, stop);
        window.finish(watched)
    })?;
    // 只在隔离窗口成功退出后消费本轮一次性令牌。
    if window_signal::retried(&receipt, &token)? {
        stop.request_restart();
    }
    Ok(())
}

/// 关窗和终端中断都先回收子进程，再让下载服务持久化并归还数据库锁。
pub(super) fn run(develop: bool, session: (&Shutdown, &Logger), round: &mut Round) -> io::Result<()> {
    let (stop, logger) = session;
    if stop.requested() {
        return Ok(());
    }
    // 孤儿后代交还宿主，各进程组由各自的 Process 收割。
    process::adopt_descendants()?;
    // 仅正常窗口固定运行声明；校验失败时仍启动保留回滚入口的窗口。
    let runtime = match round.hello.runtime_snapshot.then(ssmt4_linux::RuntimeSession::begin).transpose() {
        Ok(runtime) => runtime,
        Err(error) => {
            round.hello.runtime_unavailable(&error);
            let event = Event::new(Level::Warning, ("resource", "runtime_unavailable"), "运行声明不可用")
                .with_error("RUNTIME_SELECTION_UNAVAILABLE", &error);
            let _delivered = logger.rust(event);
            None
        }
    };
    let launch = |socket: Option<&Path>| {
        let context = (&*round, socket, runtime.as_ref().map(ssmt4_linux::RuntimeSession::selection));
        if develop { DevServer::run(stop, logger, context) } else { desktop_session(None, session, context) }
    };
    if runtime.is_none() {
        return launch(None);
    }
    launch_with_downloads(logger, launch)
}

fn launch_with_downloads(logger: &Logger, launch: impl Fn(Option<&Path>) -> io::Result<()>) -> io::Result<()> {
    match ssmt4_linux::download::DownloadManager::new()
        .map_err(io::Error::other)
        .and_then(|manager| launch_served(&manager, logger, &launch))
    {
        Ok(result) => result,
        Err(error) => {
            let event = Event::new(Level::Warning, ("download", "service_unavailable"), "原生下载服务不可用")
                .with_error("DOWNLOAD_SERVICE_UNAVAILABLE", &error);
            let _ = logger.rust(event);
            launch(None)
        }
    }
}

// 仅在套接字启动失败且窗口还没派生时回退；真正的窗口错误始终原样传给监督者。
fn launch_served(
    manager: &ssmt4_linux::download::DownloadManager,
    logger: &Logger,
    launch: impl FnOnce(Option<&Path>) -> io::Result<()>,
) -> io::Result<io::Result<()>> {
    let mut served = false;
    let result = ssmt4_linux::proton::with_install_socket(manager, |socket| {
        served = true;
        let event = Event::new(Level::Info, ("download", "service_ready"), "原生下载服务已就绪");
        let _delivered = logger.rust(event);
        launch(Some(socket))
    });
    let closed = manager.shutdown().map_err(io::Error::other);
    if served {
        return Ok(result.and(closed));
    }
    if let Err(error) = closed {
        let _ = logger.rust(Event::new(Level::Warning, ("download", "service_shutdown"), &error.to_string()));
    }
    result.map(Ok)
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
