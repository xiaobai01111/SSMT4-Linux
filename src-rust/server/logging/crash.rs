//! Panic hook 将现场交给统一日志，不在异常线程中打开文件或收集环境。

use super::{Event, Level, business::relay::PanicPipe};
use std::{
    panic::PanicHookInfo,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(not(test))]
use std::sync::Once;

// hook 属于整个进程；库的单元测试沿用测试框架自己的 hook。
#[cfg(not(test))]
pub(super) fn install() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| std::panic::set_hook(Box::new(record)));
}

#[cfg(not(test))]
fn record(info: &PanicHookInfo<'_>) {
    // 共享宿主继续把现场交给会话入口，不使用助手 stderr 协议。
    let cause = info.payload_as_str().filter(|text| text.len() <= 2048);
    let mut event = panic_event(info, cause);
    event.local_origin();
    super::business::try_record_panic(event);
}

pub(super) fn install_helper(id: String) {
    // 初始探测不在异常线程执行；非管道目标保留原 hook。
    let Ok(Some(pipe)) = PanicPipe::for_stderr() else { return };
    let emitted = AtomicBool::new(false);
    std::panic::set_hook(Box::new(move |info| {
        // 展开中的第二次 panic 仍由 Rust 终止进程，不重复提交诊断。
        if emitted.swap(true, Ordering::Relaxed) {
            return;
        }
        // 先裁剪借用文本再复制，在 UTF-8 边界保留可编码的原因。
        let cause = info
            .payload_as_str()
            .map(|text| &text[..text.floor_char_boundary(512)])
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("Rust panic 无可用文本");
        let mut event = panic_event(info, Some(cause));
        event.operation_id = Some(id.clone());
        event.process_id = Some(std::process::id());
        // 管道忙或失效仍须按原 panic 展开；不写同步回退或递归诊断。
        drop(pipe.emit(event));
    }));
}

fn panic_event(info: &PanicHookInfo<'_>, cause: Option<&str>) -> Event {
    // 不运行 payload 自定义 Display，也不在异常线程上解析回溯。
    let mut event = Event::unlocated(Level::Critical, ("panic", "panic"), "Rust 线程发生 panic");
    event.code = Some("RUST_PANIC".into());
    event.target = Some("core.panic".into());
    event.cause = cause.map(str::to_owned);
    if let Some(location) = info.location() {
        event.file = Some(location.file().to_owned());
        event.line = Some(location.line());
    }
    event
}
