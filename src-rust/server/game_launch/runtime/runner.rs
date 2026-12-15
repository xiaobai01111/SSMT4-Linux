//! 私有游戏执行器。输入来自持有游戏租约的宿主，不接受桌面 IPC 直接调用。
mod steps;
use super::super::{
    capture::{Stage, errno},
    session::scope,
};
use super::{bridge, execution};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::ExitCode,
};

// 错误回执仅包含阶段、公开类别和计数；从不携带启动参数或环境变量。
struct Report {
    stage: Option<Stage>,
    category: Option<&'static str>,
    counts: Option<Value>,
    framed: bool,
}

fn invalid() -> io::Error {
    io::Error::other("游戏执行器请求无效。")
}

// 诊断链路断开不能改变已创建游戏的退出状态。
pub(super) fn frame(value: &Value) -> bool {
    writeln!(io::stdout().lock(), "{value}").is_ok()
}

fn read(stream: impl Read) -> io::Result<Value> {
    // 最多读取限额外一个字节，拒绝截断的启动请求。
    let mut bytes = Vec::new();
    const LIMIT: u64 = 64 * 1024 * 1024;
    stream.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid());
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

// 只有内层执行器写计数。外层执行器等后置脚本退出再发送终帧。
fn counts(session: &Path, counts: Option<Value>) -> io::Result<()> {
    let path = session.join("counts");
    if let Some(value) = counts {
        let file = File::options().write(true).mode(0o600).create_new(true).open(path)?;
        serde_json::to_writer(file, &value)?;
        return Ok(());
    }
    // 没有创建进程时允许没有计数，特殊文件不能使终态读取阻塞。
    let opened = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let end = read(file.take(65536))?;
    if end["kind"] != "counts" {
        return Err(invalid());
    }
    frame(&end);
    Ok(())
}

// 只有真实会话可交付游戏计划。私有调试动作不在桌面命令白名单内。
fn admit(action: &str, session: &Path) -> io::Result<()> {
    match action {
        "launch" => scope::own(session),
        "payload" => scope::publish(session),
        "scope" => Ok(()),
        #[cfg(debug_assertions)]
        "direct" | "mount" | "stage" => Ok(()),
        _ => Err(invalid()),
    }
}

impl Report {
    fn failed_stage(&self, code: Option<&str>) {
        // 系统 errno 与 stderr 中已识别的固定原因共用一个类别字段。
        if self.framed
            && let Some(stage) = self.stage
        {
            let mut value = json!({"kind":"failed","stage":stage});
            if let Some(category) = self.category.or(code) {
                value["category"] = json!(category);
            }
            frame(&value);
        }
    }

    fn failure(&self, error: io::Error) -> u8 {
        let code = errno(&error);
        self.failed_stage(code);
        // 文件系统错误只携带固定类别，脚本与游戏输出另有独立的采集通道。
        let suffix = code.map(|code| format!(" ({code})")).unwrap_or_default();
        let _ = writeln!(io::stderr().lock(), "SSMT4_GAME_FAILURE: {error}{suffix}");
        if self.stage.is_none() { 2 } else { 1 }
    }

    fn launch(&mut self, mut input: Value, session: &Path) -> io::Result<u8> {
        // 独立集成测试可使用草稿。正式启动只消费宿主在锁内验证的不可变计划。
        #[cfg(debug_assertions)]
        if input["plan"].is_null() {
            let env = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
            input["plan"] = super::plan::build(&input, env, true)?;
        }
        let plan = input["plan"].take();
        if !plan.is_object() {
            return Err(invalid());
        }
        // 只向游戏组转交执行计划，不转发宿主持有的登记或资源凭据。
        let payload = json!({"plan":plan,"pre":plan["scripts"]["pre"],"target":input["target"],"diagnostics":input["diagnostics"],"environmentModule":input["environmentModule"]});
        self.stage = Some(Stage::Spawn);
        let outcome = if plan["dx12"].is_object() { bridge::mounted(&payload, session)? } else { scope::run(session, &payload)? };
        // 组内进程已经报告游戏错误，不在父层重复生成一条创建进程失败。
        let steps = execution::inspect("execution-cleanup", &json!({"post":plan["scripts"]["post"],"cleanup":outcome["cleanup"]}))?;
        self.steps(steps, &plan, &input["target"])?;
        let failed = outcome["failed"] == true;
        if !failed && !self.framed {
            frame(&json!({"completed":true}));
        }
        Ok(u8::from(failed))
    }

    fn dispatch(&mut self, action: &str, session: &Path) -> io::Result<u8> {
        admit(action, session)?;
        // 组内执行器必须先完成登记，随后父进程才会向 stdin 交付请求。
        let input = read(io::stdin().lock())?;
        self.framed = input["diagnostics"].is_object();
        self.run_in_environment(action, (session, input))
    }

    // 保留已确认的环境标识，直到工作器完成本次动作。
    fn run_in_environment(&mut self, action: &str, (session, input): (&Path, Value)) -> io::Result<u8> {
        let name = input["environmentModule"].as_str().map(str::to_owned);
        let run = || self.execute(action, (session, input));
        super::environment::scoped(name.as_deref(), run)
    }

    // 只有已获准且完成握手的动作进入环境上下文。
    fn execute(&mut self, action: &str, (session, input): (&Path, Value)) -> io::Result<u8> {
        if action == "payload" {
            self.payload(input)?;
            return Ok(0);
        }
        match action {
            "scope" => scope::run(session, &input).map(scope_code),
            "launch" => self.launch(input, session),
            _ => self.fixture(action, session, input),
        }
    }

    #[cfg(not(debug_assertions))]
    fn fixture(&mut self, _: &str, _: &Path, _: Value) -> io::Result<u8> {
        Err(invalid())
    }

    // 调试模式下允许集成夹具分别核验挂载、文件暂存和管道采集。
    #[cfg(debug_assertions)]
    fn fixture(&mut self, action: &str, session: &Path, input: Value) -> io::Result<u8> {
        let value = match action {
            "mount" => bridge::mounted(&input, session)?,
            "stage" => bridge::staging_fixture(&input)?,
            "direct" => {
                // 未开启采集时只回传阶段；开启时必须维持协议的最后一帧为计数。
                let result = self.payload(input);
                let reply = if self.framed { self.counts.take() } else { Some(json!({"stage":self.stage})) };
                if let Some(value) = reply {
                    frame(&value);
                }
                result?;
                return Ok(0);
            }
            _ => return Err(invalid()),
        };
        frame(&value);
        Ok(0)
    }
}

// 挂载脚本保留 20 至 22 这三个状态，区分组内失败与挂载工具本身的错误。
fn scope_code(outcome: Value) -> u8 {
    if outcome["failed"] != true {
        20
    } else if outcome["cleanup"] == true {
        21
    } else {
        22
    }
}

fn finalize(report: Report, action: &str, session: &Path) {
    if !report.framed {
        return;
    }
    // 停止或采集失败可能没有终帧，日志缺口不能覆盖游戏退出码。
    let result = match action {
        "launch" => counts(session, None),
        "payload" if report.counts.is_some() => counts(session, report.counts),
        _ => return,
    };
    if result.is_err() {
        frame(&json!({"kind":"unavailable"}));
    }
}

pub fn runtime_worker(args: &[OsString]) -> ExitCode {
    let [action, session] = args else { return ExitCode::FAILURE };
    let action = action.to_str().unwrap_or_default();
    let session = Path::new(session);
    // 读取或解析失败时尚无可靠诊断配置，错误只发往旁路。
    let mut report = Report { stage: Some(Stage::Preparation), framed: false, category: None, counts: None };
    let code = report.dispatch(action, session).unwrap_or_else(|error| {
        let code = report.failure(error);
        if action == "scope" { 22 } else { code }
    });
    finalize(report, action, session);
    ExitCode::from(code)
}
