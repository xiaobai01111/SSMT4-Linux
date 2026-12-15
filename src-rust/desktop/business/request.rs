//! 窗口只提交参数和声明的字节数；允许的正文、上下文和运行能力由宿主推导。
//! 不在此处解析安装路径或资源内容，业务助手仍执行各自的校验。

mod metadata;

use serde::{Deserialize, Serialize};
use ssmt4_linux::logging::valid_operation;
use std::{env, ffi::OsString, io, path::Path};

use super::{DISPLAY_SIZE, GAME_EVENTS, NATIVE_LOG, OPERATION_ID, RESOURCE_PROGRESS, invalid};

// 首帧上限独立于正文，宿主无需先分配整个上传才知道操作是否存在。
pub(super) const HEADER_LIMIT: usize = 32 * 1024;
// 最长的下载配置命令包含命令名、set、五个数值和代理偏好。
const MAX_ARGUMENTS: usize = 8;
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

    fn valid(&self) -> bool {
        [self.width, self.height].into_iter().all(|value| (1..=99_999).contains(&value))
    }
}

#[derive(Clone, Copy)]
// 这些能力由操作白名单产生，不从页面或客户端环境中反序列化。
pub(super) struct Operation {
    pub(super) max_input: usize,
    // 只有游戏可在窗口关闭后脱离监督进程组。
    pub(super) game: bool,
    // 进度事件只允许使用为对应动作建立的专用通道。
    progress: bool,
    // 互动校验使用逐步许可，不把连接当作通用 stdin。
    pub(super) check: bool,
}

impl Operation {
    const fn input(max_input: usize) -> Self {
        Self { max_input, game: false, progress: false, check: false }
    }
}

impl Request {
    pub(super) fn from_window(args: &[OsString]) -> io::Result<Self> {
        // 参数不是 shell 文本；不可无损转为 UTF-8 的 OS 参数不能传入协议。
        let arguments: Vec<_> = args.iter().map(|arg| arg.to_str().map(str::to_owned).ok_or_else(invalid)).collect::<io::Result<_>>()?;
        let operation_id = window_operation_id()?;
        let command = arguments.first().map(String::as_str);
        let action = arguments.get(1).map(String::as_str);
        let launch = command == Some("ui-game-profile") && matches!(action, Some("launch" | "launch-publisher"));
        let apply = command == Some("resource-update") && action == Some("desktop-apply");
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
        self.validate_header()?;
        // 使用有界借用，不复制可能很长的路径字符串。
        let mut args = [""; MAX_ARGUMENTS];
        for (slot, arg) in args.iter_mut().zip(&self.arguments) {
            *slot = arg;
        }
        let operation = allowed(&args[..self.arguments.len()]).ok_or_else(invalid)?;
        // 即使参数合法，客户端也不能扩大此操作的事件、显示和进度能力。
        let game_context = self.game_events || self.display.is_some();
        if self.input > operation.max_input || (game_context && !operation.game) || (self.progress && !operation.progress) {
            return Err(invalid());
        }
        Ok(operation)
    }

    fn validate_header(&self) -> io::Result<()> {
        // 未通过这一层的请求不会消耗读取正文的预算，也不能让非窗口操作进入白名单。
        let oversized =
            self.arguments.len() > MAX_ARGUMENTS || self.arguments.iter().any(|arg| arg.len() > 16 * 1024 || arg.contains('\0'));
        let valid_id = self.operation_id.as_deref().is_none_or(valid_operation);
        let valid_display = self.display.as_ref().is_none_or(Display::valid);
        if oversized || !valid_id || !valid_display { Err(invalid()) } else { Ok(()) }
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
    ("ui-mod-management", mod_management),
    ("ui-migoto", mod_management),
    ("ui-metadata", metadata::allowed),
    ("ui-preferences", preferences),
    ("ui-download-config", download_config),
    ("ui-storage", storage),
    ("ui-versions", components),
];

fn allowed(args: &[&str]) -> Option<Operation> {
    let (command, args) = args.split_first()?;
    if let Some((_, rule)) = WINDOW_COMMANDS.iter().find(|(name, _)| name == command) {
        return rule(args);
    }
    match *command {
        "ui-game-media" if args.is_empty() => Some(Operation::input(ssmt4_linux::MEDIA_REQUEST_LIMIT)),
        command => diagnostics(command, args),
    }
}

fn diagnostics(command: &str, args: &[&str]) -> Option<Operation> {
    // 独立探针不读业务正文；开发向导命令不能进入发行版桥接器。
    match (command, args) {
        ("ui-autostart", [] | ["enable" | "disable"])
        | ("ui-minidump" | "runtime-declarations", [])
        | ("ui-host-info" | "ui-system-dependencies", ["desktop"])
        | ("ui-version", ["read" | "check" | "check-preview" | "edit"]) => Some(Operation::input(0)),
        #[cfg(ssmt4_database_dev)]
        ("ui-onboarding", [] | ["complete"]) => Some(Operation::input(0)),
        _ => None,
    }
}

fn preferences(args: &[&str]) -> Option<Operation> {
    // 令牌只从受限正文读取；只有当前页面登记的偏好键能通过位置参数修改。
    Some(Operation::input(match args {
        [] | ["github-token" | "desktop-home-games"] | ["github-token", "clear"] => 0,
        ["github-token", "save"] => 256,
        ["desktop-home-games", "add" | "select" | "remove", id] if game_id(id) => 0,
        [key, value] if preference(key, value) => 0,
        _ => return None,
    }))
}

fn download_config(args: &[&str]) -> Option<Operation> {
    // 桌面保存只接收有界正文，其余参数形式兼容旧版助手。
    match args {
        [] => Some(Operation::input(0)),
        ["save"] => Some(Operation::input(ssmt4_linux::download::DOWNLOAD_SETTINGS_LIMIT)),
        ["set", active, connections, file, bandwidth, timeout, extra @ ..]
            if extra.len() <= 1 && [active, connections, file, bandwidth, timeout].iter().all(|value| value.parse::<u64>().is_ok()) =>
        {
            Some(Operation::input(0))
        }
        _ => None,
    }
}

fn storage(args: &[&str]) -> Option<Operation> {
    // 省略路径表示恢复对应默认值；显式目标不能相对窗口的 cwd 解释。
    match args {
        [] | ["cancel" | "restart"] | ["set", "data" | "config"] => Some(Operation::input(0)),
        ["set", "data" | "config", path] if Path::new(path).is_absolute() => Some(Operation::input(0)),
        _ => None,
    }
}

fn components(args: &[&str]) -> Option<Operation> {
    // 共用原生的命令形状，无需重复声明一套窗口专用的参数规则。
    ssmt4_linux::proton::valid_version_library_request(args).then(|| Operation::input(0))
}

fn resources(args: &[&str]) -> Option<Operation> {
    // 选择器只能按资源标识查询。已核实的预览作为私有正文回送，不在 argv 暴露。
    match args {
        ["edit-sources" | "games" | "desktop-check" | "desktop-restore"] => Some(Operation::input(0)),
        ["desktop-check" | "desktop-restore", source] if !source.is_empty() && source.len() <= 128 => Some(Operation::input(0)),
        ["game-art", id, "icon" | "background"] if game_id(id) => Some(Operation::input(0)),
        ["desktop-read"] => Some(Operation::input(8 * MIB)),
        ["desktop-apply"] => Some(Operation { progress: true, ..Operation::input(8 * MIB) }),
        _ => runtime_resources(args),
    }
}

fn runtime_resources(args: &[&str]) -> Option<Operation> {
    // 页面只发固定指令；三个摘要由上一次已核验的预览回执提供。
    let allowed = match args {
        ["runtime-status" | "runtime-check" | "runtime-rollback"] => true,
        ["runtime-apply", commit, origin, digest] => runtime_receipt([commit, origin, digest]),
        _ => false,
    };
    allowed.then(|| Operation::input(0))
}

fn runtime_receipt([commit, origin, digest]: [&str; 3]) -> bool {
    let sizes = (commit.len(), origin.len(), digest.len());
    matches!(sizes, (40 | 64, 64, 64)) && [commit, origin, digest].iter().all(|value| value.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn game_profile(args: &[&str]) -> Option<Operation> {
    // 发行方启动另外绑定正整数安装代次，不能以第三项提交可执行路径。
    if let ["launch-publisher", id, job] = args {
        let valid_job = !job.starts_with('0') && job.bytes().all(|b| b.is_ascii_digit()) && job.parse::<i64>().is_ok();
        return (game_id(id) && valid_job).then(launch_operation);
    }
    let [action, id] = args else { return None };
    game_id(id).then(|| game_action(action)).flatten()
}

fn game_action(action: &str) -> Option<Operation> {
    // 游戏进程独立于窗口。只有实际启动可以在桌面退出后继续运行。
    if action == "launch" {
        return Some(launch_operation());
    }
    Some(Operation::input(match action {
        "read" | "runtime-tokens" | "session" => 0,
        "open-prefix" | "backup-prefix" | "rebuild-prefix" => 16 * 1024 - 1,
        "stop" => 32,
        _ => profile_input_limit(action)?,
    }))
}

fn profile_input_limit(action: &str) -> Option<usize> {
    match action {
        // 桌面保存必须带编辑基线，旧命令行的整份替换入口不向窗口开放。
        "edit" => Some(ssmt4_linux::PROFILE_EDIT_LIMIT),
        "patch" | "preview" | "paths" | "loader-check" | "migoto-check" | "import-draft" => Some(8 * MIB),
        _ => None,
    }
}

fn launch_operation() -> Operation {
    Operation { game: true, ..Operation::input(0) }
}

fn mod_management(args: &[&str]) -> Option<Operation> {
    // 部署及两种撤销入口共用 4 KiB 请求上限，均直接交给宿主。
    let [action] = args else { return None };
    let max_input = match *action {
        "read" => 0,
        "deploy" | "undeploy" | "undeploy-retired" | "local" | "releases" | "remote-mods" => 4096,
        "save" | "mods" | "mod-folder" | "inspect-mod-assets" | "open-mod-assets" => 64 * 1024,
        _ => return None,
    };
    Some(Operation::input(max_input))
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn game_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 96 && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

fn preference(key: &str, value: &str) -> bool {
    match (key, value) {
        ("appearance", "default")
        | ("theme", "dark" | "light" | "system")
        | ("language", "zh-CN" | "en")
        | ("closeToTray" | "confirmExit" | "checkUpdatesOnStart" | "includePrereleases" | "showLinks", "true" | "false") => true,
        // 配置打开前，原生助手按与 Electron 共用的模式检查具体范围。
        ("contentOpacity" | "contentBlur" | "titlebarHeight", value) => value.parse::<u8>().is_ok(),
        _ => false,
    }
}
