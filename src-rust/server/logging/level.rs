//! 上游等级归一化与开发、生产采集策略。

use serde::{Deserialize, Serialize};
use std::{ffi::OsString, io};

// 下标与等级声明顺序对应；Serde 别名仅用于读取旧记录。
const NAMES: [&str; 9] = ["OFF", "ALL", "UNKNOWN", "TRACE", "DEBUG", "INFO", "WARNING", "ERROR", "FATAL"];

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
// 保留 Rust 调用者的枚举名；JSONL 只写标准名，但继续接受旧拼写。
#[serde(rename_all = "UPPERCASE")]
pub enum Level {
    Off,
    All,
    Unknown,
    Trace,
    Debug,
    Info,
    #[serde(rename = "WARNING", alias = "WARN")]
    Warning,
    Error,
    #[serde(rename = "FATAL", alias = "CRITICAL")]
    Critical,
}

impl Level {
    // 上游可保留自己的等级词，三个输出端统一为四个等级。
    pub(crate) fn unified(self) -> Self {
        match self {
            Self::Unknown => Self::Info,
            Self::Trace => Self::Debug,
            Self::Critical => Self::Error,
            other => other,
        }
    }

    pub(crate) fn visible(self, source: Source, development: bool) -> bool {
        // 开发模式放宽原生采集，但渲染器入口始终只接受告警及以上事件。
        let minimum = if source == Source::Nuxt {
            Self::Warning
        } else if development {
            Self::Debug
        } else {
            Self::Info
        };
        self.unified() >= minimum
    }

    pub(crate) fn development_level(development: bool) -> Self {
        if development { Self::Debug } else { Self::Info }
    }

    pub const EVENTS: [Self; 7] = [Self::Trace, Self::Debug, Self::Info, Self::Warning, Self::Error, Self::Critical, Self::Unknown];

    pub fn as_str(self) -> &'static str {
        NAMES[self as usize]
    }

    // 筛选命令不应进入事件管道或历史记录。
    pub fn is_event(self) -> bool {
        !matches!(self, Self::Off | Self::All)
    }

    /// 只传入适配器已识别的等级词，不从流名称或整段文本猜测严重度。
    pub fn from_native(level: &str) -> Self {
        let name = level.trim();
        let aliases = [("err", Self::Error), ("notice", Self::Info), ("fixme", Self::Debug)];
        aliases
            .into_iter()
            .find_map(|(alias, level)| name.eq_ignore_ascii_case(alias).then_some(level))
            .or_else(|| Self::named(name, str::eq_ignore_ascii_case))
            .unwrap_or(Self::Unknown)
    }

    // 外部组件的历史缩写与新输出拼写都可归一化。
    fn named(name: &str, equals: impl Fn(&str, &str) -> bool) -> Option<Self> {
        let aliases = [("WARN", Self::Warning), ("CRITICAL", Self::Critical)];
        Self::EVENTS[..6]
            .iter()
            .map(|&level| (level.as_str(), level))
            .chain(aliases)
            .find_map(|(label, level)| equals(name, label).then_some(level))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
// 宿主入口选择来源，事件载荷不携带可由调用者伪造的 Source。
pub enum Source {
    Nuxt,
    Rust,
    Electron,
    External,
    System,
}

#[derive(Clone, Debug, Default)]
pub struct Policy {
    development: bool,
}

impl Policy {
    /// 开发入口决定等级；重新连接的桌面写者继承开发服务器标志。
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> io::Result<(Self, Vec<OsString>)> {
        let args: Vec<_> = args.into_iter().collect();
        if args.iter().any(|arg| {
            let name = arg.to_string_lossy().to_ascii_lowercase();
            name.starts_with("--nuxt-logs") || name.starts_with("--rust-logs")
        }) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "日志等级由开发或生产启动方式决定"));
        }
        let development =
            args.first().is_some_and(|mode| mode == "dev" || (mode == "log-writer" && std::env::var_os("SSMT4_DESKTOP_PORT").is_some()));
        Ok((Self { development }, args))
    }

    pub(crate) fn development(development: bool) -> Self {
        Self { development }
    }

    pub fn enabled(&self, source: Source, level: Level) -> bool {
        level.visible(source, self.development)
    }
}
