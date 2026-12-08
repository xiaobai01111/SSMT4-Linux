//! Nuxt CLI 和 Chromium 有各自的文本格式。保留它们实际提供的级别和源码位置。

use regex::Regex;
use ssmt4_linux::logging::{Event, Level};
use std::{borrow::Cow, sync::LazyLock};

// 覆盖 Chromium 的单/双 PID 前缀及 file:line、file(line) 两种源码位置。
static CHROMIUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[\d+(?::\d+)*:[\d/.]+:(\w+):([^]\r\n(]+?)(?::|\()(\d+)\)?\]\s*(.*)$").expect("固定 Chromium 诊断格式"));
// consola、Vite 及 Node 允许在等级前写模块名、插件名或进程号。只认开头的等级。
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ix)^(?:(?:\[[^]\r\n]{1,128}\]|\(node:\d+\))\s*)*?\[?(fatal|critical|internal\ server\ error|[a-z]*error|[a-z]*warning|warn|info|debug|trace|success|log)(?:\]|:|\s|$)")
        .expect("固定开发工具等级格式")
});
static ESCAPES: LazyLock<Regex> = LazyLock::new(|| {
    // 既移除颜色控制，也移除终端超链接中的不可见 URL。
    Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))").expect("固定终端转义格式")
});

pub(super) fn plain(text: &str) -> Cow<'_, str> {
    ESCAPES.replace_all(text, "")
}

pub(super) fn severity(text: &str) -> Option<Level> {
    // 别把出处当成实际等级：两个解析器的第一个捕获组才是上游声明的级别。
    if let Some(fields) = header(text) {
        return Some(named(&fields[1]));
    }
    // clack 在普通终端与 ASCII 环境分别用符号显示同一个等级。
    match text.split_whitespace().next()? {
        "x" | "×" | "✖" | "✘" | "■" => Some(Level::Error),
        "!" | "▲" | "⚠" | "⚠️" => Some(Level::Warning),
        "•" | "●" | "◆" | "*" | "√" | "✔" | "i" | "ℹ" | "➜" => Some(Level::Debug),
        _ => None,
    }
}

fn header(text: &str) -> Option<regex::Captures<'_>> {
    CHROMIUM.captures(text).or_else(|| HEADER.captures(text))
}

// 只对已识别的工具头部判断后缀，不从正文中的错误类名推测等级。
fn named(label: &str) -> Level {
    let name = label.to_ascii_lowercase();
    // TypeError 和 DeprecationWarning 同样遵从各自在 Node 中的原始等级。
    if name.ends_with("error") {
        return Level::Error;
    }
    if name.ends_with("warning") {
        return Level::Warning;
    }
    match name.as_str() {
        "success" | "log" => Level::Info,
        "verbose" => Level::Debug,
        other => Level::from_native(other),
    }
}

pub(super) fn event(module: &str, text: &str, level: Level) -> Event {
    let mut entry = Event::unlocated(level, (module, "process_output"), "子进程输出");
    entry.native_level = header(text).map(|fields| fields[1].to_owned());
    let detail = runtime_detail(&mut entry, text);
    if matches!(level, Level::Debug | Level::Info) {
        entry.message = detail.into();
    } else {
        // 面向用户的操作说明固定，底层诊断按原文进入 cause。
        diagnostic_cause(&mut entry, detail);
    }
    // 本地兜底是固定诊断；进入宿主管道后仍应按真实等级记录。
    if module == "electron"
        && let Some((event, code, message)) = electron_fallback(text)
    {
        entry.event = event.into();
        entry.level = Level::Error;
        entry.code = Some(code.into());
        entry.message = message.into();
        entry.cause = None;
    }
    entry
}

fn diagnostic_cause(entry: &mut Event, detail: &str) {
    let (code, message) = match entry.module.as_str() {
        "chromium" => ("CHROMIUM_OUTPUT", "Chromium 运行时诊断"),
        "electron" => ("ELECTRON_OUTPUT", "Electron 运行时诊断"),
        _ => ("NUXT_CLI_OUTPUT", "Nuxt 开发服务器诊断"),
    };
    entry.code = Some(code.into());
    entry.message = message.into();
    entry.cause = Some(detail.into());
}

fn runtime_detail<'a>(event: &mut Event, text: &'a str) -> &'a str {
    if event.module != "electron" {
        return text;
    }
    let Some(fields) = CHROMIUM.captures(text) else {
        return text;
    };
    // 四个捕获组全部必填。只有 Chromium 头部给出的正行号才进入记录。
    let (_, [_, file, line, detail]) = fields.extract();
    event.module = "chromium".into();
    event.target = Some("electron.chromium".into());
    event.file = Some(file.into());
    event.line = line.parse().ok().filter(|n| *n > 0);
    detail
}

pub(super) fn extract_stack(event: &mut Event) {
    let Some(cause) = event.cause.as_mut() else {
        return;
    };
    let Some((summary, frames)) = cause.split_once('\n') else {
        return;
    };
    // V8 堆栈包含异常标题，stack 保留这一完整结构。
    if frames.lines().all(|line| line.trim_start().starts_with("at ")) {
        let summary = summary.to_owned();
        event.stack = Some(std::mem::replace(cause, summary));
    }
}

fn electron_fallback(text: &str) -> Option<(&'static str, &'static str, &str)> {
    let message = text.get(23..)?.strip_prefix(" ERROR [electron] ")?;
    let (event, code) = match message {
        "原生日志通道不可用" => ("log_channel_failed", "ELECTRON_LOG_CHANNEL"),
        "ELECTRON_DESKTOP_HANDOFF 交接原生桌面启动器失败" => ("desktop_handoff_failed", "ELECTRON_DESKTOP_HANDOFF"),
        "ELECTRON_DESKTOP_BOOTSTRAP 初始化桌面运行环境失败" => ("desktop_bootstrap_failed", "ELECTRON_DESKTOP_BOOTSTRAP"),
        _ => return None,
    };
    Some((event, code, message))
}
