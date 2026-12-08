//! 历史没有启动页或授权提示的完整上下文；只返还能验证的公开内容。

use crate::logging::{
    Source, controls, profile,
    public_text::{HIDDEN, has_credentials},
    valid_operation,
};
use regex::Regex;
use std::sync::LazyLock;

static HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3} (?:DEBUG|INFO|WARNING|ERROR) \[([\w.-]{1,96})\] ")
        .expect("固定公开日志行头")
});
// 只识别带明确路径边界和后缀的加载证据，不回显任意组件正文。
macro_rules! driver_path {
    () => {
        r"(?:/|[a-z]:[\\/])(?:[\p{L}\p{N} ._+@()\[\]-]+[\\/])*[\p{L}\p{N}._+@()\[\]-]+"
    };
}

static VULKAN_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\A(?:\[Vulkan Loader\][ ]*(?:INFO|DEBUG|WARNING|ERROR):|(?:INFO|DEBUG|WARNING|ERROR)[ ]*\|[ ]*(?:DRIVER|LAYER|LOADER):)",
        r"[ ]+(?:opening|found|reading|loading)[ ]+",
        driver_path!(),
        r"\.(?:json|so(?:\.[0-9]+)*)\z",
    ))
    .expect("固定 Vulkan 加载诊断语法")
});
static COMPONENT_REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\A(?:",
        r"(?:info:[ ]*)?(?:DXVK(?:[- ]NVAPI)?|Wine)[: -]+v?[0-9]{1,6}(?:\.[0-9]{1,6}){1,3}(?:[-+][a-z0-9_.-]{1,36})?",
        r"|(?:info:[ ]*)?Driver *: *(?:NVIDIA|AMD|Intel|RADV|Mesa|anv)(?: v?[0-9]{1,6}(?:\.[0-9]{1,6}){1,3})?",
        r"|VKD3D-Proton: (?:[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}|[a-f0-9]{15,16}\+?)",
        r"|info: +D3D11InternalCreateDevice: Using feature level [0-9]{1,2}_[0-9]",
        r"|(?:info|debug): +DXVK: +(?:loading |cache [0-9]{1,9}/[0-9]{1,9} at )",
        driver_path!(),
        r"\.(?:cache|dll)",
        r"|(?:[0-9]+\.[0-9]+:)?(?:[a-f0-9]{1,8}:){1,2}(?:err|warn|fixme|trace):(?:module|loaddll):load Loaded ",
        driver_path!(),
        r"\.dll)\z",
    ))
    .expect("固定组件诊断语法")
});
static PROTON_BUILD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\AProton: (?:[0-9]{9,12} )?(?:(?:GE|UMU|ULWGL|Wine)-Proton|dwproton|Proton(?:-CachyOS)?)[ -]",
        r"(?:experimental|hotfix|v?[0-9][a-z0-9_.+-]{0,70})\z",
    ))
    .expect("固定 Proton 构建语法")
});
static PROTON_COMPARISON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\AProton 启动自报：(?:command|WINEDEBUG|WINEDLLOVERRIDES) (?:match|different|unknown)\z").expect("固定 Proton 自报语法")
});
static CAPTURE_STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A游戏命令已(?:启动（PID [0-9]{1,10}）|退出（(?:exitCode=-?[0-9]{1,10}|signal=[0-9]{1,3})）)\z")
        .expect("固定游戏执行状态语法")
});
static LEGACY_DETAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\A(?:(?:argv|env)\[|(?:Proton: *)?(?:command(?: line)?|env(?:ironment)?|",
        r"effective (?:WINEDEBUG|WINEDLLOVERRIDES)) *:)",
    ))
    .expect("固定旧启动明细前缀")
});

// 仅固定授权引导可见。旧版本曾把即时凭据混在同一个消息的附加内容中。
const AUTH_REQUEST: &str = "Nuxt DevTools 请求授权";
const AUTH_HELP: &str = "Nuxt DevTools 请求授权。请在项目目录的另一终端运行 pnpm devtools:auth，将授权码粘贴回面板。";

pub(super) fn preview(line: &str) -> String {
    // 不能验证行边界或来源时，不尝试展示裸格式中的任何正文。
    if line.contains(['\r', '\t']) || controls::has_controls(line) {
        return HIDDEN.into();
    }
    let Some(head) = HEAD.captures(line) else { return HIDDEN.into() };
    // 来源必须在内置表内；格式正确的旧扩展标签也不能证明其归属。
    let target = head.get(1).expect("行头总有来源").as_str();
    let Some(source) = profile::registry().history_source(target) else { return HIDDEN.into() };
    let (prefix, raw) = line.split_at(head.get(0).expect("正则总有完整匹配").end());
    // 显示错误的关联标签会给任意后缀一个可信外观，先收回不能验证的部分。
    let body = checked_correlation(raw);
    // 去掉重复次数仅用于匹配证据；通过检查的原行仍保留重复计数。
    let claim = without_repeat(body);
    let visible = if claim.starts_with(AUTH_REQUEST) && !matches!(claim, AUTH_REQUEST | AUTH_HELP) {
        // 旧授权码没有标签，URL、提示和裸码都曾放在这个固定消息的 cause 中。
        AUTH_REQUEST
    } else if LEGACY_DETAIL.is_match(claim) || source == Source::External && !native_evidence(target, claim) || has_credentials(body) {
        HIDDEN
    } else {
        body
    };
    if visible == raw { line.to_owned() } else { format!("{prefix}{visible}") }
}

fn checked_correlation(body: &str) -> &str {
    // 诊断 ID 后只允许计数或本程序定义的堆栈分隔，不信任任意拼接内容。
    let Some((message, suffix)) = body.split_once(" [诊断 ") else { return body };
    if suffix.split_once(']').is_some_and(|(id, tail)| valid_operation(id) && (without_repeat(tail).is_empty() || tail.starts_with(" | ")))
    {
        body
    } else {
        message
    }
}

fn without_repeat(text: &str) -> &str {
    text.rsplit_once(" *").filter(|(_, count)| count.parse::<u64>().is_ok_and(|count| count > 1)).map_or(text, |(body, _)| body)
}

fn native_evidence(target: &str, text: &str) -> bool {
    // 旧 argv 页可能只剩分离式参数的值；裸游戏输出也没有任何可依赖的前缀。
    matches!(text, HIDDEN | "[DISCARDED]")
        || COMPONENT_REPORT.is_match(text)
        || match target {
            "graphics.vulkan.loader" => VULKAN_PATH.is_match(text),
            "runtime.wine.seh" => safe_backtrace(text),
            "runtime.proton.launch" => PROTON_BUILD.is_match(text) || PROTON_COMPARISON.is_match(text),
            "application.launch" | "application.exit" => CAPTURE_STATUS.is_match(text),
            _ => literal_evidence(target, text),
        }
}

// 只允许采集器生成的固定状态；同样的文案不能证明另一个来源。
fn literal_evidence(target: &str, text: &str) -> bool {
    matches!(
        (target, text),
        ("graphics.vkd3d", "已报告图形设备初始化")
            | ("graphics.gpu.device", "VK_ERROR_DEVICE_LOST")
            | ("application.crash", "wine: Unhandled page fault" | "wine: Unhandled exception")
            | ("application.resource", "游戏命令资源采样")
            | ("application.lifecycle", "采集器已排空" | "采集器已报告统计，但未确认排空")
    )
}

fn safe_backtrace(text: &str) -> bool {
    // 只保留已遮蔽的旧栈帧边界，不能凭 Backtrace 前缀回显任意路径。
    text == "Backtrace:"
        || text.strip_prefix("Backtrace: | ").is_some_and(|stack| stack.split(r"\n").all(|line| matches!(line, HIDDEN | "[DISCARDED]")))
}
