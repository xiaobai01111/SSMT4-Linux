//! Core 操作的错误及上下文。

use std::{any::Any, error::Error, fmt, sync::Arc};

pub(crate) type CoreResult<T> = Result<T, CoreError>;

/// 可供调用方匹配的稳定错误码。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ErrorCode {
    Initialization,
    /// 当前状态拒绝这次启动、关闭或状态转换。
    InvalidTransition,
    /// 共享状态的锁中毒，或任务等待所需的同步状态已损坏。
    Synchronization,
    /// 工作线程试图通过句柄或关闭 Core 来等待自身。
    Lifecycle,
    /// Core 尚未进入 Running 或已开始关闭，提交者可以据此判断任务未被接受。
    TaskRejected,
    /// 提交通过状态检查后，操作系统仍可能无法创建工作线程。
    TaskSpawn,
    #[cfg_attr(not(test), expect(dead_code, reason = "由应用任务返回执行错误"))]
    TaskFailed,
    /// 在线程边界捕获到任务展开的 panic。
    TaskPanicked,
    MultipleTaskFailures,
}

/// 操作上下文沿用底层错误码，聚合错误则保留各个任务的失败原因。
#[derive(Clone, Debug)]
pub(crate) enum CoreError {
    Failure { code: ErrorCode, cause: Arc<dyn Error + Send + Sync> },
    Context { operation: String, source: Box<CoreError> },
    TaskFailures(Vec<CoreError>),
}

impl CoreError {
    /// 以共享所有权保存原始错误，使多个等待者都能追溯到同一个底层原因。
    pub(crate) fn new(code: ErrorCode, cause: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::Failure { code, cause: Arc::from(cause.into()) }
    }

    pub(crate) fn code(&self) -> ErrorCode {
        match self {
            Self::Failure { code, .. } => *code,
            Self::Context { source, .. } => source.code(),
            Self::TaskFailures(_) => ErrorCode::MultipleTaskFailures,
        }
    }

    /// 在现有错误外记录出错的操作，例如初始化、任务名或关闭步骤。
    pub(super) fn context(self, operation: impl Into<String>) -> Self {
        Self::Context { operation: operation.into(), source: Box::new(self) }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failure { cause, .. } => write!(f, "[{:?}] {cause}", self.code()),
            Self::Context { operation, source } => write!(f, "{operation}: {source}"),
            Self::TaskFailures(errors) => {
                write!(f, "[{:?}] {} background tasks failed", self.code(), errors.len())?;
                for error in errors {
                    write!(f, "\n  {error}")?;
                }
                Ok(())
            }
        }
    }
}

impl Error for CoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Failure { cause, .. } => Some(cause.as_ref()),
            Self::Context { source, .. } => Some(source.as_ref()),
            // 标准错误链每层只有一个 source，聚合结果中的各个原因存放在 TaskFailures 列表中。
            Self::TaskFailures(_) => None,
        }
    }
}

/// 初始化和后台任务共用同一种 panic 文本提取方式，也能识别非字符串载荷。
pub(super) fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic with a non-string payload".to_owned()
    }
}
