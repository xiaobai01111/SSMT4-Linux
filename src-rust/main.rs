//! 应用入口先处理只读参数与探测协议，启动服务时才建立日志会话。

mod desktop;
mod helper_reply;
mod opengl;
use helper_reply::finish as storage_reply;

use desktop::startup::{Attempt, Launch};
use ssmt4_linux::logging::{Event, Level, Logger, Policy};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    process::ExitCode,
    time::Instant,
};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    if env::var_os("SSMT4_DESKTOP_BUSINESS").is_some() {
        return desktop::business::forward(&args.collect::<Vec<_>>()).unwrap_or(ExitCode::FAILURE);
    }
    // 顶层查询不需要探针、日志或用户目录；即使没有图形会话也能直接回答。
    if let Some(reply) = public_query(args.peek().and_then(|arg| arg.to_str())) {
        return storage_reply(reply);
    }
    helper_reply::start();
    let status = run(args);
    // 只等待本进程的原生助手诊断；不把业务 stdout 当作日志通道。
    ssmt4_linux::logging::flush_native_redirect();
    status
}

fn public_query(command: Option<&str>) -> Option<io::Result<()>> {
    match command? {
        "--help" | "-h" => Some(write_help(io::stdout().lock())),
        "--version" => Some(writeln!(io::stdout().lock(), "{}", ssmt4_linux::BUILD_ID)),
        _ => None,
    }
}

fn run(mut args: std::iter::Peekable<impl Iterator<Item = OsString>>) -> ExitCode {
    // 动态库助手的退出码和输出属于探测协议，不能创建应用会话。
    if let Some(status) = ssmt4_linux::library_probe_exit().or_else(ssmt4_linux::game_installer_exit) {
        return status;
    }
    // 探针和维护命令即使参数无效也不能启动普通日志会话。
    match args.peek().and_then(|command| command.to_str()) {
        Some("ui-opengl") => return storage_reply(opengl::reply(args.skip(1), io::stdout().lock())),
        #[cfg(ssmt4_database_dev)]
        Some("ui-onboarding") => return storage_reply(ssmt4_linux::ui_onboarding(args.skip(1), io::stdout().lock())),
        Some("db") => return storage_reply(ssmt4_linux::database_command(args.skip(1), io::stdout().lock())),
        _ => (),
    }
    launch_with_policy(args)
}

fn write_help(mut out: impl Write) -> io::Result<()> {
    writeln!(
        out,
        "用法：
  SSMT4-Linux desktop    启动桌面（公开启动器无参数时默认）
  SSMT4-Linux --help     显示帮助（也可用 -h）
  SSMT4-Linux --version  显示版本"
    )?;
    #[cfg(debug_assertions)]
    writeln!(
        out,
        "  SSMT4-Linux dev cargo run   启动开发桌面
  SSMT4-Linux dev [Nuxt 参数]  启动浏览器开发服务"
    )?;
    for usage in ssmt4_linux::DATABASE_USAGE.iter().chain(ssmt4_linux::RESOURCE_UPDATE_USAGE) {
        writeln!(out, "  {usage}")?;
    }
    Ok(())
}

fn launch_with_policy(args: impl Iterator<Item = OsString>) -> ExitCode {
    let parsed = Policy::parse(args);
    match parsed {
        Ok((policy, args)) => launch(policy, args),
        Err(error) => {
            // 启动参数失败也保留独立文件，以默认 ERROR 记录合法语法。
            let logger = Logger::for_user(Policy::default());
            failed(&logger, ("arguments", "LOG_ARGUMENTS"), error)
        }
    }
}

fn launch(policy: Policy, args: Vec<OsString>) -> ExitCode {
    let mut args = args.into_iter();
    let name = args.next();
    let command = name.as_deref().and_then(OsStr::to_str);
    // 只读助手不打开活动数据库，也不产生独立日志会话。
    if let Some(result) = local_query(command, args.as_slice()) {
        return storage_reply(result);
    }
    if matches!(command, Some("desktop" | "dev")) {
        return launch_desktop(policy, command == Some("dev"), args);
    }
    // 诊断正文写入固定目录；策略保存才需要活动布局的租约。
    if command == Some("log-writer") {
        let logger = Logger::for_user(policy).share();
        let start = Instant::now();
        let served = logger.serve(io::stdin().lock(), io::stdout().lock());
        return logged_result(&logger, (start, "应用会话已关闭"), served);
    }
    // 公开启动器显式传入 desktop；直接运行内部宿主仍保留无参数 Core 入口。
    if command.is_none() {
        return ssmt4_linux::native_exit(&Logger::for_user(policy).share());
    }
    launch_with_storage(policy, (command, args.as_slice()))
}

fn launch_desktop(policy: Policy, develop: bool, args: std::vec::IntoIter<OsString>) -> ExitCode {
    // 直接调用发行版二进制也不能绕过安装入口启动 Nuxt 开发服务。
    if develop && !cfg!(debug_assertions) {
        return storage_reply(Err(io::Error::other("生产构建不支持开发模式")));
    }
    // 只有浏览器的开发命令由 Nuxt CLI 接管；失败只使用终端日志。
    if develop && args.as_slice() != [OsStr::new("cargo"), OsStr::new("run")] {
        let error = desktop::web_dev(args);
        return failed(&Logger::terminal(policy), ("web_dev", "NUXT_START"), error);
    }
    supervise(policy, develop)
}

fn local_query(command: Option<&str>, args: &[OsString]) -> Option<io::Result<()>> {
    let out = io::stdout().lock();
    let reply = match command? {
        "ui-metadata" => ssmt4_linux::metadata::ui_metadata(args, io::stdin().lock(), out),
        "metadata-session" => desktop::metadata::helper(args, io::stdin().lock(), out),
        "ui-system-dependencies" => ssmt4_linux::ui_system_dependencies(args, out),
        "ui-system-info" => ssmt4_linux::ui_system_info(args, out),
        "ui-storage" => ssmt4_linux::ui_storage(args, out),
        _ => return None,
    };
    Some(reply)
}

/// 用户从设置中重启时沿用原来的桌面模式和日志选项，下一轮才获得新的存储租约。
fn supervise(policy: Policy, develop: bool) -> ExitCode {
    // 同一宿主可能开启第二次会话，信号注册要覆盖两轮之间释放数据库的间隙。
    let stop = match desktop::Shutdown::install() {
        Ok(stop) => stop,
        Err(error) => {
            return failed(&Logger::terminal(policy), ("signal_setup", "SIGNAL_SETUP"), error);
        }
    };
    let mut mode = DesktopMode { develop, resources_selected: false };
    let mut retry = false;
    loop {
        // 前一轮返回时日志、下载服务和所有租约均已析构，新窗口才能使用另一套位置。
        let status = match Launch::begin(retry) {
            Launch::Normal(attempt) => {
                retry = false;
                desktop_round(&policy, &mut mode, (&stop, attempt))
            }
            Launch::Rescue { failures } => {
                // 只有救援窗口的确认回执会让监督器再进入循环。
                retry = true;
                let logger = Logger::terminal(policy.clone());
                let start = Instant::now();
                let result = desktop::run_rescue(&stop, &logger, failures);
                logged_result(&logger, (start, stop.closed_message()), result)
            }
        };
        if status != ExitCode::SUCCESS || !stop.take_restart() {
            return status;
        }
    }
}

// 只有已知写助手能加入活动布局；引导独占切换布局，其他命令均不取得租约。
fn lease_for(command: Option<&str>) -> Option<io::Result<std::fs::File>> {
    match command {
        Some("storage-bootstrap") => Some(ssmt4_linux::storage_session(true)),
        Some(
            "ui-preferences"
            | "ui-download-config"
            | "ui-game-profile"
            | "ui-migoto"
            | "ui-proton"
            | "ui-dxvk"
            | "ui-vkd3d"
            | "resource-update"
            | "ui-version"
            | "download-center-host",
        ) => Some(ssmt4_linux::writer_session()),
        _ => None,
    }
}

fn without_lease(policy: Policy, command: Option<&str>) -> ExitCode {
    // 过期桌面助手命令须直接失败，以免一次只读请求启动业务库。
    if command.is_some_and(|name| name.starts_with("ui-")) {
        return storage_reply(Err(io::Error::new(io::ErrorKind::Unsupported, "未知桌面助手命令")));
    }
    ssmt4_linux::native_exit(&Logger::for_user(policy).share())
}

fn launch_with_storage(policy: Policy, invocation: (Option<&str>, &[OsString])) -> ExitCode {
    // 保持租约到日志、下载和窗口全部关闭。已运行会话发起的助手只加入当前布局。
    let Some(session) = lease_for(invocation.0) else { return without_lease(policy, invocation.0) };
    // 原生管道调用需要结构化错误供窗口显示；命令行则保留终端错误码。
    let _lease = match session {
        Ok(file) => file,
        Err(error) if env::var_os("SSMT4_NATIVE_LOG_PIPE").is_some() => {
            return storage_reply(Err(error));
        }
        Err(error) => {
            return failed(&Logger::terminal(policy), ("Initialization", "STORAGE_LAYOUT"), error);
        }
    };
    dispatch_with_lease(invocation)
}

fn dispatch_with_lease((command, args): (Option<&str>, &[OsString])) -> ExitCode {
    match command {
        // 引导回执供 Chromium 在打开用户档案前同步读取。
        Some("storage-bootstrap") => storage_reply(ssmt4_linux::storage_bootstrap(io::stdout().lock())),
        Some(kind @ ("ui-preferences" | "ui-download-config" | "ui-game-profile" | "ui-migoto")) => settings_reply(kind, args),
        Some("ui-version") => storage_reply(ssmt4_linux::program_version(args, io::stdout().lock())),
        Some(kind @ ("ui-proton" | "ui-dxvk" | "ui-vkd3d" | "resource-update" | "download-center-host")) => resource_reply(kind, args),
        _ => ExitCode::FAILURE,
    }
}

// 设置助手共用回执；外观和下载配置不读取 stdin，游戏与导入器配置从中取载荷。
fn settings_reply(command: &str, args: &[OsString]) -> ExitCode {
    let out = io::stdout().lock();
    storage_reply(match command {
        "ui-download-config" => ssmt4_linux::download::ui_download_config(args, out),
        "ui-preferences" => ssmt4_linux::ui_preferences(args, out),
        "ui-game-profile" => ssmt4_linux::ui_game_profile(args, io::stdin().lock(), out),
        "ui-migoto" => ssmt4_linux::ui_migoto(args, io::stdin().lock(), out),
        _ => return ExitCode::FAILURE,
    })
}

// 资源助手统一使用 JSON 标准输出与存储错误回执。
fn resource_reply(command: &str, args: &[OsString]) -> ExitCode {
    let out = io::stdout().lock();
    storage_reply(match command {
        // 显式 Git 仓库仅用于来源清单，软件包安装仍由各自的资源助手负责。
        // 独立 Electron 的宿主加入已经激活的存储租约；stdin 关闭后才释放。
        "download-center-host" if args.is_empty() => ssmt4_linux::proton::download_center_host(),
        "resource-update" => ssmt4_linux::resource_command(args, out),
        "ui-proton" => ssmt4_linux::proton::ui_proton(args, out),
        "ui-dxvk" => ssmt4_linux::proton::ui_dxvk(args, out),
        "ui-vkd3d" => ssmt4_linux::proton::ui_vkd3d(args, out),
        _ => return ExitCode::FAILURE,
    })
}

struct DesktopMode {
    develop: bool,
    resources_selected: bool,
}

impl DesktopMode {
    fn select_resources(&mut self) -> io::Result<()> {
        // 同一个监督进程只选择一次来源；重启会重新取得布局，但不会切换开发模式。
        if !self.resources_selected {
            ssmt4_linux::select_desktop_resources(self.develop)?;
            self.resources_selected = true;
        }
        Ok(())
    }
}

// 宿主始终比所有生产者长寿，直到下载服务关闭后才释放文件锁。
fn desktop_round(policy: &Policy, mode: &mut DesktopMode, (stop, attempt): (&desktop::Shutdown, Attempt)) -> ExitCode {
    if let Err(error) = mode.select_resources() {
        return storage_reply(Err(error));
    }
    let mut round = match desktop::metadata::Round::start_round() {
        Ok(round) => round,
        Err(e) => {
            return failed(&Logger::terminal(policy.clone()), ("Initialization", "METADATA_SESSION"), e);
        }
    };
    let logger = Logger::for_user(policy.clone()).share();
    let _debug = logger.rust(Event::new(Level::Debug, ("logging", "session_start"), "已启用 Rust 调试日志"));
    let start = Instant::now();
    let result = round.prepare_window().and_then(|()| desktop::run(mode.develop, (stop, &logger), &round));
    let closed = round.finish_window(result.is_ok(), stop.requested()).and_then(|outcome| attempt.finish(outcome));
    logged_result(&logger, (start, stop.closed_message()), result.and(closed))
}

fn logged_result(logger: &Logger, (start, message): (Instant, &str), result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => {
            let event = Event::new(Level::Info, ("launcher", "session_closed"), message).elapsed_since(start);
            let _delivered = logger.rust(event);
            ExitCode::SUCCESS
        }
        Err(error) => failed(logger, ("session_failed", "SESSION_FAILED"), error),
    }
}

// 两个输出端均失效时仍按实际业务错误返回失败，绝不因记录日志重新进入启动路径。
fn failed(logger: &Logger, kind: (&str, &str), error: io::Error) -> ExitCode {
    let event = Event::new(Level::Error, ("launcher", kind.0), "应用启动或运行失败").with_error(kind.1, &error);
    let _delivered = logger.rust(event);
    ExitCode::FAILURE
}
