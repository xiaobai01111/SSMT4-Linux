//! 窗口只提交参数和声明的字节数；允许的正文、上下文和运行能力由宿主推导。
//! 不在此处解析安装路径或资源内容，业务助手仍执行各自的校验。

use serde::{Deserialize, Serialize};
use ssmt4_linux::{
    logging::valid_operation,
    metadata::{DIAGNOSTIC_EXPORT_INPUT_LIMIT, PORTABLE_SETTINGS_INPUT_LIMIT},
};
use std::{env, ffi::OsString, io, path::Path};
use uuid::Uuid;

use super::{DISPLAY_SIZE, GAME_EVENTS, NATIVE_LOG, OPERATION_ID, RESOURCE_PROGRESS, invalid};

// 首帧上限独立于正文，宿主无需先分配整个上传才知道操作是否存在。
pub(super) const HEADER_LIMIT: usize = 32 * 1024;
const MIB: usize = 1024 * 1024;

// 桌面桥只接收已有 Electron 调用的明确字段；业务正文仍由原生操作验证。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub(super) arguments: Vec<String>,
    pub(super) operation_id: Option<String>,
    pub(super) display: Option<Display>,
    pub(super) game_events: bool,
    pub(super) progress: bool,
    pub(super) input: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Display {
    pub(super) width: u32,
    pub(super) height: u32,
}

impl Display {
    fn from_dimensions(size: &str) -> Option<Self> {
        let (width, height) = size.split_once('x')?;
        let width = width.parse().ok()?;
        let height = height.parse().ok()?;
        Some(Self { width, height })
    }
}

#[derive(Clone, Copy)]
// 这些能力由操作白名单产生，不从页面或客户端环境中反序列化。
pub(super) struct Operation {
    pub(super) max_input: usize,
    // 只有游戏可在窗口关闭后脱离监督进程组。
    pub(super) game: bool,
    // 只有需要 Node 兼容工具的助手才能获得宿主运行时路径。
    pub(super) runtime: bool,
    progress: bool,
    // 互动校验使用逐步许可，不把连接当作通用 stdin。
    pub(super) check: bool,
}

impl Operation {
    const fn input(max_input: usize) -> Self {
        Self { max_input, game: false, runtime: false, progress: false, check: false }
    }
}

impl Request {
    pub(super) fn from_window(args: &[OsString]) -> io::Result<Self> {
        // 参数不是 shell 文本；不可无损转为 UTF-8 的 OS 参数不能传入协议。
        let arguments: Vec<_> = args.iter().map(|arg| arg.to_str().map(str::to_owned).ok_or_else(invalid)).collect::<io::Result<_>>()?;
        let operation_id = window_operation_id()?;
        let command = arguments.first().map(String::as_str);
        let action = arguments.get(1).map(String::as_str);
        let launch = command == Some("ui-game-profile") && action == Some("launch");
        let apply = command == Some("resource-update") && action == Some("apply");
        // 非启动操作不解释继承的显示尺寸，也不接受该通道的事件标志。
        let display = if launch {
            env::var_os(DISPLAY_SIZE).map(|size| size.to_str().and_then(Display::from_dimensions).ok_or_else(invalid)).transpose()?
        } else {
            None
        };
        Ok(Self {
            arguments,
            operation_id,
            display,
            game_events: launch && flag(GAME_EVENTS, "3")?,
            progress: apply && flag(RESOURCE_PROGRESS, "1")?,
            input: 0,
        })
    }

    pub(super) fn validate(&self) -> io::Result<Operation> {
        // 先核对头部约束，后续才根据确切命令选择输入上限。
        if self.arguments.len() > 7
            || self.arguments.iter().any(|arg| arg.len() > 16 * 1024 || arg.contains('\0'))
            || self.operation_id.as_deref().is_some_and(|id| !valid_operation(id))
            || self.display.as_ref().is_some_and(|size| !(1..=99_999).contains(&size.width) || !(1..=99_999).contains(&size.height))
        {
            return Err(invalid());
        }
        // 头部参数最多七个；使用有界借用，不复制可能很长的路径字符串。
        let mut args = [""; 7];
        for (slot, arg) in args.iter_mut().zip(&self.arguments) {
            *slot = arg;
        }
        let operation = allowed(&args[..self.arguments.len()]).ok_or_else(invalid)?;
        // 即使参数合法，客户端也不能扩大此操作的事件、显示和进度能力。
        if self.input > operation.max_input
            || (!operation.game && (self.game_events || self.display.is_some()))
            || (self.progress && !operation.progress)
        {
            return Err(invalid());
        }
        Ok(operation)
    }
}

fn window_operation_id() -> io::Result<Option<String>> {
    // 日志开关和操作号必须配对，防止将无关助手计入另一次诊断。
    match (env::var_os(NATIVE_LOG), env::var_os(OPERATION_ID)) {
        (None, None) => Ok(None),
        (Some(flag), Some(id)) if flag == "1" => Ok(Some(id.into_string().map_err(|_| invalid())?)),
        _ => Err(invalid()),
    }
}

fn flag(name: &str, expected: &str) -> io::Result<bool> {
    match env::var_os(name) {
        None => Ok(false),
        Some(value) if value == expected => Ok(true),
        _ => Err(invalid()),
    }
}

// 每个命令只交给一个参数校验器；校验失败不回退为较宽的操作。
type ArgumentRule = fn(&[&str]) -> Option<Operation>;
const WINDOW_COMMANDS: &[(&str, ArgumentRule)] = &[
    ("resource-update", resources),
    ("ui-game-profile", game_profile),
    ("ui-migoto", migoto),
    ("ui-metadata", metadata),
    ("ui-preferences", preferences),
    ("ui-download-config", download_config),
    ("ui-storage", storage),
];

fn allowed(args: &[&str]) -> Option<Operation> {
    let (command, args) = args.split_first()?;
    if let Some((_, rule)) = WINDOW_COMMANDS.iter().find(|(name, _)| name == command) {
        return rule(args);
    }
    match *command {
        "ui-proton" | "ui-dxvk" | "ui-vkd3d" => components(command, args),
        command => diagnostics(command, args),
    }
}

fn diagnostics(command: &str, args: &[&str]) -> Option<Operation> {
    // 独立探针不读业务正文；开发向导命令不能进入发行版桥接器。
    match (command, args) {
        ("ui-system-dependencies" | "ui-system-info" | "ui-opengl", []) | ("ui-version", ["read" | "check" | "edit"]) => {
            Some(Operation::input(0))
        }
        #[cfg(ssmt4_database_dev)]
        ("ui-onboarding", [] | ["complete"]) => Some(Operation::input(0)),
        _ => None,
    }
}

fn preferences(args: &[&str]) -> Option<Operation> {
    // 令牌只从受限正文读取；只有当前页面登记的偏好键能通过位置参数修改。
    Some(Operation::input(match args {
        [] | ["github-token" | "home-games"] | ["github-token", "clear"] => 0,
        ["github-token", "save"] => 256,
        ["home-games", "add" | "select" | "remove", id] if game_id(id) => 0,
        [key, value] if preference(key, value) => 0,
        _ => return None,
    }))
}

fn download_config(args: &[&str]) -> Option<Operation> {
    // 所有下载设置都在参数中；具体值域仍由业务入口检查。
    match args {
        [] => Some(Operation::input(0)),
        ["set", active, connections, file, bandwidth, timeout]
            if [active, connections, file, bandwidth, timeout].iter().all(|value| value.parse::<u64>().is_ok()) =>
        {
            Some(Operation::input(0))
        }
        _ => None,
    }
}

fn storage(args: &[&str]) -> Option<Operation> {
    // 省略路径表示恢复对应默认值；显式目标不能相对窗口的 cwd 解释。
    match args {
        [] | ["cancel"] | ["set", "data" | "config"] => Some(Operation::input(0)),
        ["set", "data" | "config", path] if Path::new(path).is_absolute() => Some(Operation::input(0)),
        _ => None,
    }
}

fn components(command: &str, args: &[&str]) -> Option<Operation> {
    // 卸载只收稳定版本 ID；只有 Proton 支持登记和忘记外接工具目录。
    match args {
        ["local" | "remote"] | ["remote", "--refresh"] => Some(Operation::input(0)),
        ["remove", id] if release_id(id) => Some(Operation::input(0)),
        ["import" | "forget", path] if command == "ui-proton" && Path::new(path).is_absolute() => Some(Operation::input(0)),
        _ => None,
    }
}

fn resources(args: &[&str]) -> Option<Operation> {
    // 完成检查后，应用阶段要同时携带所选提交和来源指纹，才允许进度帧。
    match args {
        ["desktop-status" | "edit-sources" | "games" | "restore"] => Some(Operation::input(0)),
        ["check" | "restore", source] if !source.is_empty() && source.len() <= 128 => Some(Operation::input(0)),
        ["game-art", id, "icon" | "background"] if game_id(id) => Some(Operation::input(0)),
        ["apply", commit, origin] if (hex(commit, 40) || hex(commit, 64)) && hex(origin, 64) => {
            Some(Operation { progress: true, ..Operation::input(0) })
        }
        _ => None,
    }
}

fn game_profile(args: &[&str]) -> Option<Operation> {
    // 所有启动配置操作都使用同一类稳定 ID，没有位置参数可以充当运行入口。
    let [action, id] = args else { return None };
    game_id(id).then(|| game_action(action)).flatten()
}

fn game_action(action: &str) -> Option<Operation> {
    // 游戏进程独立于窗口；预览和保存可使用运行时，但没有脱离权限或游戏事件。
    if action == "launch" {
        return Some(Operation { game: true, runtime: true, ..Operation::input(0) });
    }
    Some(match action {
        "read" | "session" => Operation::input(0),
        "save" | "preview" | "paths" | "migoto-check" => Operation { runtime: true, ..Operation::input(8 * MIB) },
        "open-prefix" | "backup-prefix" | "rebuild-prefix" => Operation::input(16 * 1024 - 1),
        "stop" => Operation::input(32),
        _ => return None,
    })
}

fn migoto(args: &[&str]) -> Option<Operation> {
    // 部署需要 Node 模式；列表和配置动作不能继承它的运行授权。
    let [action] = args else { return None };
    if *action == "deploy" {
        return Some(Operation { runtime: true, ..Operation::input(4096) });
    }
    Some(Operation::input(match *action {
        "read" => 0,
        "undeploy" | "local" | "releases" | "remote-mods" => 4096,
        "save" | "mods" | "mod-folder" | "inspect-mod-assets" | "open-mod-assets" => 64 * 1024,
        _ => return None,
    }))
}

fn metadata(args: &[&str]) -> Option<Operation> {
    // 便携设置和报告都不通过位置参数选择文件；窗口桥只给指定正文限额。
    let bytes = match args {
        ["status" | "check" | "safe-repair" | "cancel" | "history" | "diagnostic-report" | "portable-export"]
        | ["check", "--browser-unavailable"] => 0,
        ["check-interactive"] | ["check-interactive", "--browser-unavailable"] => {
            return Some(Operation { check: true, ..Operation::input(0) });
        }
        ["export-report"] => DIAGNOSTIC_EXPORT_INPUT_LIMIT,
        ["portable-inspect" | "portable-preview" | "portable-restore"] => PORTABLE_SETTINGS_INPUT_LIMIT,
        _ => return metadata_recovery(args),
    };
    Some(Operation::input(bytes))
}

fn metadata_recovery(args: &[&str]) -> Option<Operation> {
    // 命令只确认计划，发布由原生启动维护；浏览器帧另受当前会话地址校验。
    Some(Operation::input(match args {
        ["history", cursor] if cursor.parse::<i64>().is_ok_and(|n| n > 0) => 0,
        ["plan" | "rebuild" | "rebuild-browser-profile"] | ["plan" | "rebuild", "--browser-unavailable"] => MIB,
        ["browser-prepare" | "browser-finish", session, origin]
        | ["browser-observe", session, origin, "start" | "check" | "sample" | "close"]
            if Uuid::parse_str(session).is_ok() && browser_origin(origin) =>
        {
            16 * MIB
        }
        _ => return None,
    }))
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn game_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 96 && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

fn release_id(value: &str) -> bool {
    value.len() <= 128
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

fn browser_origin(value: &str) -> bool {
    value == "file://" || value.strip_prefix("http://127.0.0.1:").is_some_and(|port| port.parse::<u16>().is_ok_and(|port| port != 0))
}

fn preference(key: &str, value: &str) -> bool {
    match (key, value) {
        ("appearance", "default")
        | ("theme", "dark" | "light" | "system")
        | ("language", "zh-CN" | "en")
        | ("closeToTray" | "confirmExit" | "checkUpdatesOnStart" | "showLinks", "true" | "false") => true,
        // 配置打开前，原生助手按与 Electron 共用的模式检查具体范围。
        ("contentOpacity" | "contentBlur" | "titlebarHeight", value) => value.parse::<u8>().is_ok(),
        _ => false,
    }
}
