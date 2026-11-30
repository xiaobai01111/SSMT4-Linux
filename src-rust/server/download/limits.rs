//! 调度器和设置助手共用一套配置键、默认值和配额校验。

use super::super::config::{Config, Scope, Settings};
use serde::{Serialize, Serializer};
use std::{
    ffi::{OsStr, OsString},
    io,
    str::FromStr,
};

const ACTIVE_TASKS: &str = "download_max_tasks";
const CONNECTIONS: &str = "download_global_connections";
const PER_FILE: &str = "download_connections_per_task";
const GLOBAL_BPS: &str = "download_global_bps";
const NETWORK_TIMEOUT: &str = "download_network_timeout_seconds";

struct Range {
    min: u16,
    max: u16,
    default: u16,
}

impl Range {
    fn contains(&self, value: u16) -> bool {
        (self.min..=self.max).contains(&value)
    }
}

// 构建时将共享 JSON 转成整数常量，调度线程不访问文件也不解析规则。
include!(concat!(env!("OUT_DIR"), "/download_limits.rs"));

pub(super) const MAX_FILE_CONNECTIONS: u16 = PER_FILE_RANGE.max;

/// 实际连接数可以低于设置的最小上限，例如只剩一个可发放的连接。
pub(super) fn check_request_connections(has_sources: bool, connections: Option<u16>) -> io::Result<()> {
    if !has_sources || !(1..=MAX_FILE_CONNECTIONS).contains(&connections.unwrap_or(1)) {
        return Err(super::invalid(format!("至少需要一个来源，连接数须在 1 到 {MAX_FILE_CONNECTIONS} 之间")));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
/// 服务启动时固定并发和带宽配额；活动文件数不能超过总连接数。
pub struct Limits {
    /// 一个活动文件的多个范围仍只占一个文件槽。
    pub active_tasks: u16,
    pub connections: u16,
    pub per_file: u16,
    /// 整个服务共享的正文交付上限，零表示不限速。
    #[serde(serialize_with = "decimal_string")]
    pub global_bytes_per_second: u64,
    /// 每阶段网络等待上限，不限制整个文件的传输时间。
    pub network_timeout_seconds: u16,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            active_tasks: ACTIVE_TASKS_RANGE.default,
            connections: CONNECTIONS_RANGE.default,
            per_file: PER_FILE_RANGE.default,
            global_bytes_per_second: DEFAULT_BANDWIDTH,
            network_timeout_seconds: NETWORK_TIMEOUT_RANGE.default,
        }
    }
}

impl Limits {
    /// 设置页读取的是下次启动使用的快照，而不是正在运行的服务状态。
    pub(super) fn from_config(settings: &Settings) -> io::Result<Self> {
        let defaults = Self::default();
        // 配置值非法时返回具体键名，避免悄悄使用意外的网络配额。
        Ok(Self {
            active_tasks: setting(settings, ACTIVE_TASKS, defaults.active_tasks)?,
            connections: setting(settings, CONNECTIONS, defaults.connections)?,
            per_file: setting(settings, PER_FILE, defaults.per_file)?,
            global_bytes_per_second: setting(settings, GLOBAL_BPS, defaults.global_bytes_per_second)?,
            network_timeout_seconds: setting(settings, NETWORK_TIMEOUT, defaults.network_timeout_seconds)?,
        })
    }

    /// 先验证数字边界，之后发放连接时可以安全做减法。
    pub(super) fn checked(self) -> io::Result<Self> {
        let timeout = NETWORK_TIMEOUT_RANGE;
        if !timeout.contains(self.network_timeout_seconds) {
            let Range { min, max, .. } = timeout;
            return Err(super::invalid(format!("网络超时必须为 {min} 到 {max} 秒")));
        }
        if !CONNECTIONS_RANGE.contains(self.connections)
            || !ACTIVE_TASKS_RANGE.contains(self.active_tasks)
            || !PER_FILE_RANGE.contains(self.per_file)
            || self.active_tasks > self.connections
        {
            return Err(super::invalid("任务数和连接上限不一致"));
        }
        if !(0..=MAX_BANDWIDTH).contains(&self.global_bytes_per_second) {
            return Err(super::invalid(format!("配置项 {GLOBAL_BPS} 不能超过 {MAX_BANDWIDTH}")));
        }
        Ok(self)
    }

    // 目录锁内只替换本页字段，保留其他窗口先前写入的偏好。
    fn store(self, fields: &mut Settings) {
        fields.insert(ACTIVE_TASKS.into(), self.active_tasks.to_string());
        fields.insert(CONNECTIONS.into(), self.connections.to_string());
        fields.insert(PER_FILE.into(), self.per_file.to_string());
        fields.insert(GLOBAL_BPS.into(), self.global_bytes_per_second.to_string());
        fields.insert(NETWORK_TIMEOUT.into(), self.network_timeout_seconds.to_string());
    }
}

/// 每个字段按其实际存储宽度解析，出错时保留配置键名。
fn setting<T: FromStr>(settings: &Settings, key: &str, fallback: T) -> io::Result<T>
where
    T::Err: std::fmt::Display,
{
    let configured = settings.get(key);
    configured.map_or(Ok(fallback), |text| parse_setting(key, text))
}

// 配置文件和命令行都保留原始整数解析错误，例如输入超出了字段宽度。
fn parse_setting<T: FromStr>(key: &str, text: &str) -> io::Result<T>
where
    T::Err: std::fmt::Display,
{
    let parsed = text.parse();
    parsed.map_err(|e| super::invalid(format!("配置项 {key} 无效：{e}")))
}

// 带宽覆盖完整 u64，不能让渲染进程按 JavaScript 的双精度数解析。
fn decimal_string<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

fn decimal<T: FromStr>(arg: &OsStr, key: &str) -> io::Result<T>
where
    T::Err: std::fmt::Display,
{
    // 无符号整数的 parse 也接受前导加号；命令行协议只允许十进制数字。
    let text = arg
        .to_str()
        .filter(|text| text.starts_with(|c: char| c.is_ascii_digit()))
        .ok_or_else(|| super::invalid(format!("配置项 {key} 需要无符号十进制整数")))?;
    parse_setting(key, text)
}

/// 不打开下载服务。整组输入在取得配置写锁前验证，任一字段无效都不改动文件。
pub fn ui_download_config(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    let snapshot = match args {
        [] => Limits::from_config(&Config::for_user()?.load(Scope::Global)?)?.checked()?,
        [set, tasks, connections, per_file, rate, timeout] if set == "set" => {
            let limits = Limits {
                active_tasks: decimal(tasks, ACTIVE_TASKS)?,
                connections: decimal(connections, CONNECTIONS)?,
                per_file: decimal(per_file, PER_FILE)?,
                global_bytes_per_second: decimal(rate, GLOBAL_BPS)?,
                network_timeout_seconds: decimal(timeout, NETWORK_TIMEOUT)?,
            }
            .checked()?;
            Config::for_user()?.save(Scope::Global, |fields| limits.store(fields))?;
            limits
        }
        _ => {
            return Err(super::invalid("下载配置只接受无参数读取或 set 加五个数值"));
        }
    };
    Ok(serde_json::to_writer(out, &snapshot)?)
}
