//! 一个 Logger 对应一次应用启动；生产者和后台输出之间只有有界通道。

pub(crate) mod business;
mod control;
mod controls;
mod crash;
mod event;
mod facade;
mod format;
mod level;
mod limits;
mod live;
mod output;
pub(crate) use output::{cache_release, cache_scan};
mod pipeline;
pub mod profile;
mod protocol;
mod repeat;
mod sinks;
pub(super) mod storage_policy;

#[doc(hidden)]
pub use controls::strip as strip_controls;
pub use event::{Event, valid_operation};
pub use level::{Level, Policy, Source};
use pipeline::Pipeline;
use serde_json::Value;
use sinks::Location;
use std::{io, time::Duration};
use storage_policy::StoragePolicy;
use uuid::Uuid;

/// 宿主持有关闭屏障，业务线程只短暂借用生产端。
pub struct Logger {
    id: String,
    pipeline: Pipeline,
}

impl Logger {
    /// 仅输出到终端的宿主不读取存储策略，也不触碰会话目录。
    pub fn terminal(policy: Policy) -> Self {
        let session = (Uuid::new_v4().to_string(), policy);
        Self::with_output(session, (Location::None, io::stderr()))
    }

    pub fn for_user(policy: Policy) -> Self {
        let session = (Uuid::new_v4().to_string(), policy);
        let storage = StoragePolicy::load();
        let location = match storage.as_ref() {
            Ok(policy) if policy.enabled => Location::User(*policy),
            _ => Location::None,
        };
        let logger = Self::with_output(session, (location, io::stderr()));
        // 配置不可读时不猜测用户是否允许写盘，实时和终端输出仍正常工作。
        if let Err(error) = storage {
            let event = Event::new(Level::Error, ("logging", "storage_policy"), "日志存储策略无法读取，已暂停写盘");
            let _ = logger.rust(event.with_error("LOG_STORAGE_POLICY", &error));
        }
        logger
    }

    // 测试可交给独立文件夹和 Writer，不改动进程全局位置。
    fn with_output((id, policy): (String, Policy), output: (Location, impl io::Write + Send + 'static)) -> Self {
        let pipeline = Pipeline::new(id.clone(), policy, output);
        Self { id, pipeline }
    }

    pub fn session_id(&self) -> &str {
        &self.id
    }

    // 屏障只约束调用前已入队记录，不暂停仍在运行的生产者。
    pub fn flush(&self, timeout: Duration) -> io::Result<()> {
        self.pipeline.flush(timeout)
    }

    fn live_start(&self) -> u64 {
        self.pipeline.live_start()
    }

    fn live_stop(&self) {
        self.pipeline.live_stop();
    }

    pub(super) fn live_page(&self, after: u64) -> io::Result<Value> {
        self.pipeline.live_page(after)
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> Value {
        self.pipeline.stats()
    }

    /// 原生业务调用者只提交事件。stderr 留给日志，stdout 保留原生启动器的输出协议。
    pub fn rust(&self, event: Event) -> io::Result<()> {
        self.emit(Source::Rust, event)
    }

    /// 页面提交操作、警告与错误；来源、会话和生效等级由宿主决定。
    pub fn nuxt(&self, event: Event) -> io::Result<()> {
        self.emit(Source::Nuxt, event)
    }

    pub fn electron(&self, event: Event) -> io::Result<()> {
        self.emit(Source::Electron, event)
    }

    pub fn external(&self, event: Event) -> io::Result<()> {
        self.emit(Source::External, event)
    }

    pub fn system(&self, event: Event) -> io::Result<()> {
        self.emit(Source::System, event)
    }

    fn emit(&self, source: Source, event: Event) -> io::Result<()> {
        self.pipeline.ingress.push(source, event)
    }
}

/// 短命助手的异常只送回本次桌面操作，不创建或接管日志会话。
#[doc(hidden)]
pub fn install_helper_panic(id: String) {
    crash::install_helper(id);
}

/// 独立宿主在退出前排空旧 stderr 结构化管道。
#[doc(hidden)]
pub fn flush_native_redirect() {
    // 退出状态由应用业务决定；日志桥接故障不改写协议退出结果。
    drop(business::flush_relay());
}

#[cfg(test)]
mod format_tests;
#[cfg(test)]
mod level_tests;
