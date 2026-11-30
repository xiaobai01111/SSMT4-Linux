//! 桌面内的工人共享宿主持有的会话；
//! 独立下载宿主把事件交回 Electron 的专用子进程管道。

use super::{Event, Level, Logger, Policy, Source, pipeline::Ingress};
use std::{
    io,
    sync::{Arc, LazyLock, RwLock, Weak},
    time::{Duration, Instant},
};

pub(crate) mod relay;

// 生产者只持有入口句柄；业务线程不能成为会话最后一个、负责排空的持有者。
static SESSION: RwLock<Weak<Ingress>> = RwLock::new(Weak::new());
static TERMINAL: LazyLock<Logger> = LazyLock::new(|| Logger::terminal(Policy::default()));

// 用 try_read 保证 panic 或调用者不会等待会话切换。
pub(super) fn active() -> Option<Arc<Ingress>> {
    SESSION.try_read().ok()?.upgrade()
}

#[cfg(not(test))]
pub(super) fn try_record_panic(event: Event) {
    if let Some(ingress) = active() {
        drop(ingress.push(Source::Rust, event));
    }
}

impl Logger {
    pub fn share(self) -> Arc<Self> {
        let logger = Arc::new(self);
        *SESSION.write().unwrap_or_else(|error| error.into_inner()) = Arc::downgrade(&logger.pipeline.ingress);
        if !super::facade::install() {
            let event = Event::new(Level::Warning, ("logging", "facade_unavailable"), "进程已有全局日志门面；统一日志仍保留结构化入口");
            drop(logger.rust(event));
        }
        // 单元测试必须让原有 hook 报告断言；生产 panic 才接入故障报告。
        #[cfg(not(test))]
        super::crash::install();
        log::trace!(target: "core::lifecycle", "原生日志门面已接入");
        logger
    }
}

impl Event {
    /// 业务结果独立于日志设备状态，输出端负责处理降级。
    pub fn record(self) {
        if let Some(ingress) = active() {
            drop(ingress.push(Source::Rust, self));
        } else {
            drop(self.standalone());
        }
    }

    fn standalone(self) -> io::Result<()> {
        if std::env::var_os("SSMT4_NATIVE_LOG_PIPE").is_some() {
            return relay::submit(self);
        }
        // 未启用业务会话的原生助手只保留既有的恢复提示。
        if self.event == "recovery_pending" {
            return TERMINAL.rust(self);
        }
        Ok(())
    }
}

pub(super) fn flush_relay() -> io::Result<()> {
    // 两条原生降级路径共享退出期限；其中一条失败时仍尝试另一条。
    let deadline = Instant::now() + Duration::from_millis(250);
    let relay = relay::flush(deadline);
    let terminal = LazyLock::get(&TERMINAL).map_or(Ok(()), |logger| logger.flush(deadline.saturating_duration_since(Instant::now())));
    relay.and(terminal)
}

#[track_caller]
pub(crate) fn phase(module: &str, (id, game): (i64, Option<&str>), (from, to, cause): (&str, &str, Option<&str>)) {
    // 轮询与重复确认可能写入同一阶段，只记录真实转换。
    if from == to {
        return;
    }
    let level = match (to, cause) {
        ("failed", _) => Level::Error,
        (_, Some(_)) => Level::Warning,
        _ => Level::Info,
    };
    let message = format!("任务阶段 {} → {}", from, to);
    let mut event = Event::new(level, (module, "phase_changed"), &message).with_task(id);
    event.phase = Some(to.into());
    event.game_id = game.map(str::to_owned);
    event.cause = cause.map(str::to_owned);
    event.code = cause.map(|_| format!("{}_{}", module.to_ascii_uppercase(), to.to_ascii_uppercase()));
    event.record();
}

#[track_caller]
pub(crate) fn recovery(module: &str, id: Option<i64>, cause: &str) {
    if !super::repeat::first(module, id, cause) {
        return;
    }
    // 来源为已知恢复点，不把原始命令、环境或下载地址作为结构字段。
    let mut event = Event::new(Level::Warning, (module, "recovery_pending"), "任务恢复需要重新核对");
    event.code = Some("RECOVERY_PENDING".into());
    event.cause = Some(cause.into());
    event.task_id = id.map(|id| id.to_string());
    event.record();
}

#[track_caller]
pub(crate) fn container_output_failed(id: i64, cause: &str) {
    // 向导可跨桌面会话执行。
    // 读取持久退出回执的宿主负责发出设备故障。
    if !super::repeat::first("container_log", Some(id), cause) {
        return;
    }
    let mut event = Event::new(Level::Warning, ("game_install", "container_log_failed"), "无法保存向导输出").with_task(id);
    event.code = Some("CONTAINER_LOG_WRITE".into());
    event.cause = Some(cause.into());
    event.record();
}
