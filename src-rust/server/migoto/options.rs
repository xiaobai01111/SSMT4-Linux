//! Bridge 配置由原生助手校验，SQLite 回读时不会绕过同一套约束。

use super::{invalid, tool_settings::ToolSettings};
use crate::server::game_install::manifest::valid_id;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    io::{self, Read},
    path::Path,
};

// 限制 stdin 的原始字节数，而不是解码后的字符数。
const CHANGE_LIMIT: u64 = 64 * 1024;

/// 字段与 Bridge 启动器共用一份 JSON 契约。
/// 不接受安装任务 ID 等额外字段，也不为不完整的已保存设置补默认值。
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Options {
    pub executable: String,
    pub package_directory: String,
    pub library_directory: String,
    #[serde(default, deserialize_with = "optional_path", skip_serializing_if = "Option::is_none")]
    pub dx12_library: Option<String>,
    // 旧数据库仍可读，路径不再返回给界面或用于部署，下次保存自动丢弃。
    #[serde(default, deserialize_with = "optional_path", skip_serializing)]
    pub overtone_directory: Option<String>,
    // 旧版配置没有工具偏好，读取和再次保存时均可省略空集合。
    #[serde(default, skip_serializing_if = "ToolSettings::is_empty")]
    pub tools: ToolSettings,
    pub arguments: String,
    pub method: String,
    pub priority: String,
    pub delay: u32,
    pub timeout: u32,
    pub injection: String,
    pub force_rendering: bool,
    pub silent_warnings: bool,
    pub hunting: bool,
    pub export_shaders: bool,
    pub call_logging: bool,
    pub debug_logging: bool,
}

// 测试工厂也从真实的随包模板创建配置，不维护第二份默认值。
#[cfg(test)]
impl Default for Options {
    fn default() -> Self {
        Self::initial().expect("测试所需的加载器模板必须有效")
    }
}

impl Options {
    // 默认值只在不存在个人记录时使用，不能填充破损或不完整的已保存设置。
    fn initial() -> io::Result<Self> {
        let options: Self = crate::distribution::runtime("loaderDefaults.toml")?;
        options.validate()?;
        Ok(options)
    }

    // 缺行才等价于默认选项；损坏或不再有效的内容必须报告给调用者。
    pub(super) fn from_stored(stored: Option<String>) -> io::Result<Self> {
        let Some(stored) = stored else {
            return Self::initial();
        };
        Self::recovery_parse(&stored)
    }

    pub(in crate::server) fn recovery_parse(text: &str) -> io::Result<Self> {
        if text.len() as u64 > CHANGE_LIMIT {
            return Err(invalid("3DMigoto 配置超过 64 KiB。"));
        }
        let options: Self = serde_json::from_str(text).map_err(|_| invalid("3DMigoto 已存储选项格式无效。"))?;
        options.validate()?;
        Ok(options)
    }

    fn validate(&self) -> io::Result<()> {
        self.validate_bridge()?;
        self.tools.validate()?;
        for path in [&self.executable, &self.package_directory, &self.library_directory] {
            validate_path(path)?;
        }
        if let Some(path) = &self.dx12_library {
            if path.is_empty() {
                return Err(invalid("ProjectBunny DLL 必须使用有效的绝对路径。"));
            }
            validate_path(path)?;
        }
        if let Some(path) = &self.overtone_directory {
            validate_path(path)?;
        }
        // 参数保留原样，由 Bridge 解释，但不能让 NUL 截断传递给进程的内容。
        if self.arguments.contains('\0') {
            return Err(invalid("3DMigoto Bridge 参数不能含有 NUL 字符。"));
        }
        Ok(())
    }

    fn validate_bridge(&self) -> io::Result<()> {
        // 只接受 Bridge 认识的标识，不把显示文本或拼写错误交给启动器。
        if !matches!(self.method.as_str(), "direct" | "shell")
            || !matches!(self.priority.as_str(), "idle" | "belowNormal" | "normal" | "aboveNormal" | "high")
            || !matches!(self.injection.as_str(), "hook" | "direct")
        {
            return Err(invalid("3DMigoto 的 Bridge 启动选项无效。"));
        }
        // Bridge 使用有符号毫秒，超时会从秒乘以 1000 后再存入。
        if self.delay > i32::MAX as u32 {
            return Err(invalid("3DMigoto 启动延迟不能超过 2147483647 毫秒。"));
        }
        // 启动允许零延迟，但等待超时必须为正。
        if !(1..=(i32::MAX as u32) / 1000).contains(&self.timeout) {
            return Err(invalid("3DMigoto 等待超时必须在 1 至 2147483 秒之间。"));
        }
        Ok(())
    }
}

// 空字符串让启动器选择默认位置；显式路径必须是宿主上的绝对路径。
// Windows 驱动器写法不能直接用来访问本地可执行文件或目录。
fn validate_path(path: &str) -> io::Result<()> {
    if !path.is_empty() && (!Path::new(path).is_absolute() || path.contains('\0')) {
        return Err(invalid("3DMigoto 文件或目录必须使用有效的绝对路径。"));
    }
    Ok(())
}

// 缺省表示清除路径；显式 null 或其他类型不是有效的路径。
fn optional_path<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

// 全局开关和导入器设置互斥，避免将同一个请求解释为两类写入。
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
#[expect(clippy::large_enum_variant, reason = "每个请求只保留一份设置，避免为导入器选项额外分配")]
pub(super) enum Change {
    Global { enabled: bool },
    Importer { importer: String, settings: Options },
}

impl Change {
    fn validate(&self) -> io::Result<()> {
        let Self::Importer { importer, settings } = self else {
            return Ok(());
        };
        // 与资源清单使用相同的稳定标识格式；是否活动由当前清单决定。
        if !valid_id(importer) {
            return Err(invalid("3DMigoto 导入器 ID 无效。"));
        }
        settings.validate()
    }
}

/// 参数先于布局和数据库检查；只有保存动作消费 stdin。
/// 两种动作都不从命令行取设置或允许附带其他参数。
pub(super) fn requested_change(args: &[OsString], input: impl Read) -> io::Result<Option<Change>> {
    match args {
        [action] if action == "read" => Ok(None),
        [action] if action == "save" => read_change(input).map(Some),
        _ => Err(invalid("无效的 3DMigoto 配置请求。")),
    }
}

fn read_change(input: impl Read) -> io::Result<Change> {
    let mut bytes = Vec::new();
    // 多取一个字节以区分精确到达上限和被截断的请求。
    input.take(CHANGE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CHANGE_LIMIT {
        return Err(invalid("3DMigoto 配置超过 64 KiB。"));
    }
    let change: Change = serde_json::from_slice(&bytes).map_err(|error| invalid(format!("3DMigoto 配置请求无效：{error}")))?;
    change.validate()?;
    Ok(change)
}
