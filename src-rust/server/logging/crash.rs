//! Panic hook 将现场交给统一日志，不在异常线程中打开文件或收集环境。

#[cfg(not(test))]
use super::{Event, Level, business};
#[cfg(not(test))]
use std::{panic::PanicHookInfo, sync::Once};

// hook 属于整个进程；库的单元测试沿用测试框架自己的 hook。
#[cfg(not(test))]
pub(super) fn install() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| std::panic::set_hook(Box::new(record)));
}

#[cfg(not(test))]
fn record(info: &PanicHookInfo<'_>) {
    // 不运行 payload 自定义 Display，也不在可能已损坏的线程上解析回溯。
    let mut event = Event::new(Level::Critical, ("panic", "panic"), "Rust 线程发生 panic");
    event.code = Some("RUST_PANIC".into());
    event.target = Some("core.panic".into());
    event.cause = info.payload_as_str().filter(|text| text.len() <= 2048).map(str::to_owned);
    if let Some(location) = info.location() {
        event.file = Some(location.file().to_owned());
        event.line = Some(location.line());
    }
    business::try_record_panic(event);
}
