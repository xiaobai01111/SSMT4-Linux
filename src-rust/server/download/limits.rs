//! 调度器和设置助手共用一套配置键、默认值和配额校验。

use super::super::config::{Config, Scope, Settings};
use super::proxy;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read},
    str::FromStr,
};

const ACTIVE_TASKS: &str = "download_max_tasks";
const CONNECTIONS: &str = "download_global_connections";
const PER_FILE: &str = "download_connections_per_task";
const GLOBAL_BPS: &str = "download_global_bps";
const NETWORK_TIMEOUT: &str = "download_network_timeout_seconds";
// 桌面保存只允许有界正文，避免让代理输入出现在命令行。
pub const DOWNLOAD_SETTINGS_LIMIT: usize = 4096;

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

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// 服务启动时固定并发和带宽配额；活动文件数不能超过总连接数。
pub struct Limits {
    /// 一个活动文件的多个范围仍只占一个文件槽。
    pub active_tasks: u16,
    pub connections: u16,
    pub per_file: u16,
    /// 整个服务共享的正文交付上限，零表示不限速。
    #[serde(serialize_with = "decimal_string", deserialize_with = "decimal_rate")]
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
        {
            return Err(super::invalid("任务数和连接上限不一致"));
        }
        // 单项范围合规后才提示跨字段冲突。保存和调度器共用此检查，失败早于配置写入。
        if self.active_tasks > self.connections {
            let issue = crate::UiIssue::new("DOWNLOAD_TASKS_EXCEED_CONNECTIONS", "任务数和连接上限不一致");
            return Err(io::Error::new(io::ErrorKind::InvalidInput, issue));
        }
        if !(0..=MAX_BANDWIDTH).contains(&self.global_bytes_per_second) {
            return Err(super::invalid(format!("配置项 {GLOBAL_BPS} 不能超过 {MAX_BANDWIDTH}")));
        }
        Ok(self)
    }

    // 目录锁内只替换本页字段，保留其他窗口先前写入的偏好。
    fn store(self, fields: &mut Settings, proxy: Option<&str>) {
        fields.insert(ACTIVE_TASKS.into(), self.active_tasks.to_string());
        fields.insert(CONNECTIONS.into(), self.connections.to_string());
        fields.insert(PER_FILE.into(), self.per_file.to_string());
        fields.insert(GLOBAL_BPS.into(), self.global_bytes_per_second.to_string());
        fields.insert(NETWORK_TIMEOUT.into(), self.network_timeout_seconds.to_string());
        if let Some(value) = proxy {
            fields.insert(proxy::KEY.into(), value.into());
        }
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

fn decimal_rate<'de, D: Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
    // 两端只传递规范化的无符号十进制文本，拒绝 JSON 数字及前导零。
    let value = String::deserialize(input)?;
    let rate = value.parse::<u64>().map_err(serde::de::Error::custom)?;
    if rate.to_string() != value {
        return Err(serde::de::Error::custom("下载带宽格式无效"));
    }
    Ok(rate)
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

// 代理偏好和数字配额一起发布，环境变量只在下载服务内解析。
#[derive(Serialize)]
struct Snapshot<'a> {
    #[serde(flatten)]
    limits: Limits,
    proxy: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    limits: Limits,
    proxy: String,
}

fn read_save(input: impl Read) -> io::Result<Save> {
    let mut bytes = Vec::new();
    input.take(DOWNLOAD_SETTINGS_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > DOWNLOAD_SETTINGS_LIMIT {
        return Err(super::invalid("下载配置请求过长"));
    }
    // 反序列化错误可能包含输入值，不把用户填入的地址带入诊断。
    serde_json::from_slice(&bytes).map_err(|_| super::invalid("下载配置请求格式无效"))
}

fn publish(limits: Limits, selected: Option<&str>) -> io::Result<Settings> {
    // 桌面与旧版位置参数共用同一套校验，确保任何失败均早于写入。
    let limits = limits.checked()?;
    let proxy = selected.map(proxy::validate).transpose()?;
    Config::for_user()?.save(Scope::Global, |fields| limits.store(fields, proxy))
}

fn legacy_proxy(extra: &[OsString]) -> io::Result<Option<&str>> {
    // 旧版五参数写入保留已有的代理选择，额外的代理参数不能有损转换。
    extra.first().map(|value| value.to_str().ok_or_else(|| super::invalid("下载代理地址需要 UTF-8 文本"))).transpose()
}

/// 不打开下载服务。整组输入在取得配置写锁前验证，任一字段无效都不改动文件。
pub fn ui_download_config(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    let settings = match args {
        [] => Config::for_user()?.load(Scope::Global)?,
        [save] if save == "save" => {
            let request = read_save(io::stdin().lock())?;
            publish(request.limits, Some(&request.proxy))?
        }
        [set, tasks, connections, per_file, rate, timeout, extra @ ..] if set == "set" && extra.len() <= 1 => {
            let limits = Limits {
                active_tasks: decimal(tasks, ACTIVE_TASKS)?,
                connections: decimal(connections, CONNECTIONS)?,
                per_file: decimal(per_file, PER_FILE)?,
                global_bytes_per_second: decimal(rate, GLOBAL_BPS)?,
                network_timeout_seconds: decimal(timeout, NETWORK_TIMEOUT)?,
            };
            publish(limits, legacy_proxy(extra)?)?
        }
        _ => return Err(super::invalid("下载配置只接受无参数读取、save 正文或 set 加五个数值和可选代理")),
    };
    let snapshot = Snapshot { limits: Limits::from_config(&settings)?.checked()?, proxy: proxy::preference(&settings)? };
    Ok(serde_json::to_writer(out, &snapshot)?)
}
