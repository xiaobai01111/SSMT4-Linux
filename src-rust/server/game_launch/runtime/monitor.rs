//! 游戏生命周期与输出采集。stdout 仅传送受控协议帧，不与游戏或脚本的标准流共享。
mod launch;
mod lines;
pub(in crate::server) use lines::validate_resources as validate_log_resources;
mod pipes;
mod raw;
mod redirected;
mod sink;

use super::runner::frame;
use lines::Lines;
use serde_json::{Value, json};
use sink::Sink;
use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

// 数值退出码和带原因的状态文本由执行阶段统一格式化。
pub(super) struct Outcome {
    pub(super) status: Value,
    pub(super) category: Option<&'static str>,
    pub(super) counts: Option<Value>,
    pub(super) umu_import_failed: bool,
}

// 原因只补充非零退出，不能用 stderr 中的一条消息覆盖真实状态。
fn reason(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    // 故障可能来自工具或游戏，分类仅作为提示，不沿 stdout 解析用户数据。
    let rules: &[(&[&str], _, _)] = &[
        (&["error while loading shared libraries", "cannot open shared object file"], "missingSharedLibrary", "缺少共享库"),
        (&["permission denied", "operation not permitted"], "permissionDenied", "权限不足"),
        (&["no space left on device"], "diskFull", "磁盘空间不足"),
        (
            &[
                "cannot open display",
                "failed to connect to wayland display",
                "failed to connect to x11 display",
                "failed to connect to the wayland display",
                "failed to connect to the x11 display",
            ],
            "displayUnavailable",
            "无法连接图形会话",
        ),
        (&["vk_error_incompatible_driver", "failed to create vulkan instance"], "vulkanInitialization", "Vulkan 初始化失败"),
    ];
    rules.iter().find(|(keys, _, _)| keys.iter().any(|key| text.contains(key))).map(|(_, name, label)| (*name, *label))
}

impl Outcome {
    fn new(status: ExitStatus, bytes: &[u8]) -> Self {
        // 成功命令即使写入警告也保持数值零。只有异常退出才附加系统信号和固定原因。
        let code = match status.code() {
            Some(code) => json!(code),
            None => json!(status.signal().and_then(signal_hook::low_level::signal_name).unwrap_or("?")),
        };
        let message = if status.success() { None } else { reason(bytes) };
        let (category, result) = if let Some((name, label)) = message {
            let status = code.as_str().map(str::to_owned).unwrap_or_else(|| code.to_string());
            (Some(name), json!(format!("{status} · {label}")))
        } else {
            (None, code)
        };
        Self { status: result, category, counts: None, umu_import_failed: false }
    }
}

// 文件与管道共用记录和丢弃计数；每条流单独保留 UTF-8 尾字节。
struct Capture {
    sink: Sink,
    streams: [Lines; 2],
    enabled: bool,
    raw: Option<raw::Raw>,
    files: Option<redirected::Files>,
    poll: Instant,
    sample: Option<Instant>,
}

impl Capture {
    fn open(plan: &Value, settings: &Value) -> Self {
        let enabled = settings["captureOutputs"] != false;
        let mut sink = Sink::default();
        // 在命令创建前取得文件快照，只采集该命令追加或生成的部分。
        let files = enabled.then(|| redirected::Files::open(plan, &mut sink));
        // 原始字节另受独立显式开关保护；没有目标时不会接触日志目录。
        let raw = settings.get("rawOutput").map(raw::Raw::new);
        let sampling = matches!(settings["application.resource"].as_str(), Some("TRACE" | "DEBUG"));
        Self {
            sink,
            enabled,
            files,
            streams: ["application.stdout", "application.stderr"].map(Lines::new),
            raw,
            poll: Instant::now(),
            sample: (enabled && sampling).then(Instant::now),
        }
    }

    fn append(&mut self, index: usize, bytes: &[u8]) {
        if !self.enabled {
            return;
        }
        // 必须先保存原始字节，再过滤控制字符、超长行和二进制数据。
        if let Some(raw) = &mut self.raw {
            raw.append(index, bytes)
        }
        self.streams[index].chunk(bytes, &mut self.sink);
    }

    // 文件采集、资源采样与普通管道共用预算和同一个时钟。
    fn tick(&mut self, pid: u32) {
        if self.poll.elapsed() < Duration::from_millis(75) {
            return;
        }
        // 刷新堆栈的截止时间与文件轮询对齐，避免对突发输出逐行查询磁盘。
        self.poll = Instant::now();
        for stream in &mut self.streams {
            stream.flush_due(&mut self.sink);
        }
        if let Some(files) = &mut self.files {
            files.poll(&mut self.sink);
        }
        if self.sample.is_some_and(|time| time.elapsed() >= Duration::from_secs(2)) {
            self.sample = Some(self.poll);
            self.sink.sample(pid);
        }
    }

    fn finish(mut self, outcome: &mut Outcome, status: ExitStatus, eof: [bool; 2]) {
        // 进程终态来自 wait，不能由可能包含任意 JSON 的游戏日志提交。
        let mut exit = json!({"kind":"exit","code":status.code(),"signal":status.signal()});
        if let Some(reason) = outcome.category {
            exit["reason"] = json!(reason);
        }
        frame(&exit);
        for stream in &mut self.streams {
            stream.finish(&mut self.sink);
        }
        // 文件尾也可能提供 UMU 错误证据，因此先收尾再选择失败提示。
        let sources = self.files.map(|files| files.finish(&mut self.sink));
        let sink = self.sink;
        outcome.umu_import_failed = sink.umu_import_failed;
        // 包括 EOF 尾行与最后一次文件轮询，终帧交给外层在后置脚本结束后发布。
        outcome.counts = Some(json!({"kind":"counts","records":sink.records,"discarded":sink.discarded,
            "incomplete":sink.incomplete,"sources":sources,"pipeEof":{"stdout":eof[0],"stderr":eof[1]},
            "rawOutput":self.raw.map(|raw|raw.finish(eof==[true,true]))}));
    }
}

fn invalid() -> io::Error {
    io::Error::other("无效的启动计划。")
}

fn command(args: &Value, plan: &Value) -> io::Result<Command> {
    // 不经过 shell 或再次拆分，保留文件名中的空格和字面启动参数。
    let argv: Vec<String> = serde_json::from_value(args.clone())?;
    let (program, args) = argv.split_first().ok_or_else(invalid)?;
    let mut cmd = Command::new(program);
    // 仅恢复已冻结的环境；监督套接字与控制变量不能沿宿主环境传播。
    cmd.args(args)
        .current_dir(plan["files"]["cwd"].as_str().ok_or_else(invalid)?)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    environment(&mut cmd, &plan["env"])?;
    Ok(cmd)
}

fn environment(cmd: &mut Command, env: &Value) -> io::Result<()> {
    for (key, value) in env.as_object().ok_or_else(invalid)? {
        cmd.env(key, value.as_str().ok_or_else(invalid)?);
    }
    Ok(())
}

// 前后置脚本与注册表命令仅保留故障分类，不能写入游戏原始日志。
pub(super) fn script(step: &Value, plan: &Value) -> io::Result<Outcome> {
    let mut cmd = command(&step["command"], plan)?;
    if let Some(env) = step.get("env") {
        environment(&mut cmd, env)?;
    }
    pipes::wait(cmd.spawn()?, None)
}

pub(super) fn validate_logging(settings: &Value) -> io::Result<()> {
    if settings.is_object() && settings["captureOutputs"] != false {
        lines::log_policy()?;
    }
    Ok(())
}

pub(super) fn game(plan: &mut Value, settings: &Value, target: &Value) -> io::Result<Outcome> {
    // 关闭采集仍须排空 stderr，防止大输出堵塞启动。
    if !settings.is_object() {
        return pipes::wait(command(&plan["command"], plan)?.spawn()?, None);
    }
    // 先合并原生日志环境，再按实际交付的值生成启动快照。
    let (fields, events) = launch::prepare(plan, settings, target);
    let capture = Capture::open(plan, settings);
    // 管道由执行器独占，子进程没有写入生命周期帧流的描述符。
    let child = command(&plan["command"], plan)?.stdout(Stdio::piped()).spawn()?;
    // 唯有 spawn 成功才能发送 PID，输出记录须排在启动快照之后。
    frame(&json!({"kind":"start","pid":child.id(),"fields":fields}));
    for event in events {
        frame(&json!({"kind":"launch","event":event}));
    }
    pipes::wait(child, Some(capture))
}

#[cfg(test)]
mod tests {
    use super::*;
    // 子进程大幅超过管道容量，父进程只用前 4 KiB 作固定类别判定，严禁透传原文。
    fn script_status(source: &str) -> io::Result<Value> {
        let plan = json!({"files":{"cwd":"/"},"env":{}});
        let step = json!({"command":["/bin/sh","-c",source]});
        Ok(script(&step, &plan)?.status)
    }

    #[test]
    fn drains_output_and_reports_only_known_failure_categories() -> io::Result<()> {
        let status = script_status("printf 'permission denied: private' >&2; head -c 300000 /dev/zero >&2; exit 41")?;
        assert_eq!(status, "41 · 权限不足");
        assert_eq!(script_status("printf 'private_input' >&2; exit 2")?, 2);
        assert_eq!(script_status("printf 'permission denied' >&2")?, 0);
        Ok(())
    }
}
