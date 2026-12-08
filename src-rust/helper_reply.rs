//! 短命助手的 stdout 只供业务协议使用。
//! 桌面通过 stderr 取回对应诊断并交给会话写者。
use ssmt4_linux::{
    UiIssue,
    logging::{Event, Level, public_text, valid_operation},
};
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
    sync::OnceLock,
    time::Instant,
};

static START: OnceLock<Instant> = OnceLock::new();

pub(super) fn start() {
    START.get_or_init(Instant::now);
    if let Some(id) = operation_id() {
        ssmt4_linux::logging::install_helper_panic(id);
    }
}

fn context(error: &io::Error, id: String) -> Event {
    let mut args = env::args_os().skip(1);
    let module = label(args.next(), "helper");
    let action = label(args.next(), "read");
    let game = module == "ui-game-profile";
    let module = if game { "game_profile" } else { &module };
    let mut event = Event::new(Level::Error, (module, &action), "原生助手操作失败")
        .with_error("NATIVE_HELPER", error)
        .elapsed_since(*START.get_or_init(Instant::now));
    event.operation_id = Some(id);
    // 只有游戏配置入口的下一项是资源编号，其他助手的参数可能是本机路径。
    if game {
        event.game_id = args.next().and_then(|id| id.into_string().ok());
    }
    event
}

// 仅取子命令与动作名，路径、配置 JSON、环境和任意 argv 均不进入事件。
fn label(arg: Option<OsString>, default: &str) -> String {
    arg.and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty() && s.len() <= 48 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'))
        .unwrap_or_else(|| default.into())
}

fn operation_id() -> Option<String> {
    // CLI 保留原回执和 panic hook；桌面助手必须同时带两个标记。
    env::var_os("SSMT4_NATIVE_LOG_PIPE")?;
    env::var("SSMT4_OPERATION_ID").ok().filter(|v| valid_operation(v))
}

pub(super) fn finish(result: io::Result<()>) -> ExitCode {
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    if let Some(id) = operation_id() {
        // 业务回执需先于异步诊断提交，桌面据此区分操作失败与日志采集异常。
        if let Some(issue) = UiIssue::from_io(&error) {
            #[derive(serde::Serialize)]
            #[serde(rename_all = "camelCase")]
            struct BusinessError<'a> {
                kind: &'static str,
                operation_id: &'a str,
                #[serde(flatten)]
                issue: &'a UiIssue,
            }
            let mut stderr = io::stderr().lock();
            // 锁覆盖整条回执和换行，避免与同一 stderr 上的诊断帧交错。
            if serde_json::to_writer(&mut stderr, &BusinessError { kind: "businessError", operation_id: &id, issue }).is_ok() {
                let _ = stderr.write_all(b"\n");
            }
        }
        context(&error, id).record();
    } else {
        // 直接运行的助手没有会话写者；仍报告已知安全的业务原因和错误类别。
        let message = error.to_string();
        let public = public_text(&message);
        if public == message {
            eprintln!("{public}");
        } else {
            eprintln!("原生助手操作失败 [NATIVE_HELPER, {:?}]：{public}", error.kind());
        }
    }
    ExitCode::FAILURE
}

#[cfg(test)]
mod panic_tests;
