//! 部署、依赖报告和会话暂存共用只读资源校验。返回可交付成员，不接收写入目标。
mod addon;
mod selection;
// 发布接口仅供宿主调用，不属于文件查询协议。
mod transfer;
use super::{
    MigotoMode, artifacts, invalid,
    local_mods::{self, ModWorkspace},
    packages::archive,
    sources::overtone,
};
use crate::server::game_install::layout::task_path;
use crate::server::migoto::Protocol;
use crate::server::{filesystem::descriptor, game_install::transfer::decode};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
pub(crate) use selection::{resources, selected};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};
pub(crate) use transfer::{copy_bridge, stage};

const NO_BRIDGE: &str = "请在当前加载器的「桥接器程序」中选择可读取的 DX12 版 ssmt4-bridge.exe。";
const NO_LIBRARY: &str = "请为当前模式部署已登记的代理库（可读取的普通文件）。";
const INVALID_LIBRARY: &str = "DX12 3DMigoto 运行库与已登记的 SHA-256 不匹配。";
const INVALID_ADAPTER: &str = "适配器的配置文件与已登记的大小或 SHA-256 不匹配。";
const INVALID_RESHADE: &str = "托管 ReShade 运行库大小无效或与登记的 SHA-256 不匹配。";
const INVALID_OVERTONE: &str = "Overtone 运行库缺失或 SHA-256 不匹配。";
const INVALID_COMPILER: &str = "Overtone dxcompiler.dll 缺失或 SHA-256 不匹配。";

pub(super) fn path(value: &Value) -> &Path {
    // 查询可以省略可选路径，由实际消费该字段的校验返回对应提示。
    value.as_str().map_or(Path::new(""), Path::new)
}

// 允许显式选择的本地根有别名。已登记的缓存则要求每一级都是真实目录。
fn regular(path: &Path, policy: ResolveFlags) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(invalid("需要绝对文件路径。"));
    }
    // O_PATH 先固定叶项本身，设备、管道和悬空链接均不触发实际读取。
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let held = File::from(openat2(CWD, path, flags, Mode::empty(), policy)?);
    if !held.metadata()?.is_file() {
        return Err(invalid("需要普通文件。"));
    }
    let file = File::open(descriptor(&held))?;
    Ok(file)
}

// 非空要求适用于运行库与 Bridge，插件数据树可包含零字节占位项。
pub(super) fn open(path: &Path, message: &str) -> io::Result<File> {
    let file = regular(path, ResolveFlags::empty()).map_err(|_| invalid(message))?;
    if file.metadata()?.len() == 0 {
        return Err(invalid(message));
    }
    Ok(file)
}

pub(crate) fn bridge(source: &Path) -> io::Result<Value> {
    open(source, NO_BRIDGE)?;
    Ok(json!(source))
}

// 只把已核验的相对目标、来源和完整性证据交给临时挂载视图。
#[derive(Serialize, serde::Deserialize)]
struct Member {
    path: PathBuf,
    target: String,
    size: u64,
    sha256: String,
}

// 手动的 ProjectBunny 可选择本地目录别名。摘要校验仍针对同一打开的文件。
fn project_bunny(source: &Path, expected: &Value, target: &str) -> io::Result<Member> {
    let file = open(source, NO_LIBRARY)?;
    library((source, file), expected, (target, INVALID_LIBRARY))
}

fn managed(source: &Path, expected: &Value, slot: (&str, &str)) -> io::Result<Member> {
    let actual = source.canonicalize().map_err(|_| invalid(slot.1))?;
    if actual != source {
        return Err(invalid(format!("运行时文件路径含链接：{}", source.display())));
    }
    let file = regular(source, ResolveFlags::NO_SYMLINKS).map_err(|_| invalid(slot.1))?;
    library((source, file), expected, slot)
}

fn library((source, file): (&Path, File), expected: &Value, (target, message): (&str, &str)) -> io::Result<Member> {
    // 与下载缓存共用文件长度预算和 SHA-256 校验，安装包的摘要不能替代解包后成员的摘要。
    let hash = expected.as_str().ok_or_else(|| invalid(message))?;
    archive::verify_library(&file, target, &decode(hash)?).map_err(|_| invalid(message))?;
    let size = file.metadata()?.len();
    Ok(Member { path: source.to_owned(), target: target.into(), size, sha256: hash.into() })
}

fn adapter(source: &Path, expected: &Value, mode: MigotoMode) -> io::Result<Value> {
    const MISSING: &str = "请部署已登记版本的 ZZMIDX12 配置包。";
    if !source.ends_with(artifacts::adapter_config()?) {
        return Err(invalid(MISSING));
    }
    let file = open(source, MISSING)?;
    let size = file.metadata()?.len();
    // Adapter 配置会作为只读查询结果返回，读取前先限定分配大小。
    if size > 128 * 1024 {
        return Err(invalid(format!("{}：{INVALID_ADAPTER}", mode.definition().label)));
    }
    // 模板正文来自刚计算摘要的同一批字节，不能在校验后重新按路径打开。
    let mut data = Vec::new();
    (&file).take(size + 1).read_to_end(&mut data)?;
    let digest = crate::checksum::hex(Sha256::digest(&data));
    if expected != &digest || size != data.len() as u64 || file.metadata()?.len() != size {
        return Err(invalid(format!("{}：{INVALID_ADAPTER}", mode.definition().label)));
    }
    Ok(json!({"digest":digest,"ini":String::from_utf8_lossy(&data)}))
}

fn overtone_files((root, compiler): (&Path, &Path), pin: &Value, mode: MigotoMode) -> io::Result<Vec<Member>> {
    // 附件顺序与签名发行记录一致。只投影运行库，不扫描或交付安装脚本。
    let fields = ["dxgiSha256", "d3d12Sha256", "startSha256"];
    let slots = fields.into_iter().zip(&mode.definition().native()?.libraries);
    let mut files = Vec::new();
    for (name, (field, target)) in artifacts::files()?.into_iter().zip(slots) {
        files.push(managed(&root.join(name), &pin[field], (target, INVALID_OVERTONE))?);
    }
    // 老版本没有编译器附件，不得借用其他模式的 DLL 补齐。
    if let Some(config) = pin.get("compiler") {
        files.push(managed(compiler, &config["sha256"], (artifacts::compiler_library()?, INVALID_COMPILER))?);
    }
    Ok(files)
}

pub(super) fn task_id(input: &Value) -> io::Result<&str> {
    // 编号始终按十进制文本传递，保留超过 JavaScript 安全整数范围的所有数字。
    let invalid_task = || invalid("3DMigoto 需要有效的安装任务编号。");
    let task = input["taskId"].as_str().ok_or_else(invalid_task)?;
    if !path(&input["dataDir"]).is_absolute()
        || !(1..=19).contains(&task.len())
        || task.starts_with('0')
        || !task.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(invalid_task());
    }
    Ok(task)
}

pub(crate) fn layout(input: &Value, workspace: ModWorkspace) -> io::Result<Value> {
    let id = task_id(input)?;
    let data = path(&input["dataDir"]);
    let storage = artifacts::storage()?;
    let root = data.join(&storage.root);
    let task = root.join(id);
    let game = task_path(data, id);
    let declared = artifacts::importer_layout()?;
    let importer = task.join(&declared.folder);
    // 与 Mod 管理页共用工作区登记，预览只计算路径，不创建任务目录。
    let layout = workspace.layout()?;
    Ok(json!({"root":root,"game":game,"task":task,"importer":importer,"ini":importer.join(&declared.config),
        "libraries":task.join(&declared.library_folder),"bridge":task.join(&storage.direct_bridge),"mods":game.join(&layout.mods),
        "disabledMods":game.join(&layout.disabled),"shaders":game.join(&layout.shaders)}))
}

fn overtone_library(input: &Value, mode: MigotoMode) -> io::Result<Value> {
    let missing = || invalid("未登记有效的 Overtone 运行库。");
    let name = input["overtone"]["library"].as_str().ok_or_else(missing)?;
    if Path::new(name).file_name() != Some(name.as_ref()) {
        return Err(missing());
    }
    let library = local_mods::overtone::library_path_for(mode, (path(&input["dataDir"]), task_id(input)?), name)?;
    // Linux 目录可能含有 Wine 无法表示的保留字符，部署时就须向用户报告。
    if library.as_os_str().to_string_lossy().chars().any(|c| c.is_control() || r#"\:<>"|?*"#.contains(c)) {
        return Err(invalid("Overtone Mod 库路径无法表示为 Windows 路径。"));
    }
    Ok(json!(library))
}

pub(super) fn verify(input: &Value) -> io::Result<()> {
    // 真实部署的模式、依赖与摘要均已由活动清单冻结，禁止按游戏名猜测协议。
    let mode: MigotoMode = serde_json::from_value(input["mode"].clone())?;
    mode.bridge_strategy()?;
    bridge(path(&input["options"]["executable"]))?;
    match mode.protocol() {
        Protocol::Native => {
            overtone_library(input, mode)?;
            overtone_files((path(&input["overtoneFiles"]), path(&input["overtoneCompiler"])), &input["overtone"], mode)?;
        }
        Protocol::Addon => verify_addon(input, mode)?,
        Protocol::Proxy | Protocol::Adapter => {
            project_bunny(path(&input["dx12Library"]), &input["dx12"]["sha256"], &mode.definition().proxy()?.library)?;
            // 普通模式不能读取另一槽的适配器配置。
            if mode.protocol() == Protocol::Adapter {
                adapter(path(&input["adapterIni"]), &input["dx12"]["adapter"]["sha256"], mode)?;
            }
        }
        Protocol::Importer => return Err(invalid("未知的 DX12 部署模式。")),
    }
    Ok(())
}

fn verify_addon(input: &Value, mode: MigotoMode) -> io::Result<()> {
    let pin = &input["wwmiDx12"];
    addon::members(path(&input["wwmiDx12Files"]), &pin["runtimeSha256"])?;
    addon::core(input, mode)?;
    // 只有清单明确固定 ReShade 时才要求托管副本。
    if let Some(reshade) = pin.get("reshade") {
        managed(path(&input["reshadeLibrary"]), &reshade["runtimeSha256"], (&mode.definition().addon()?.host_library, INVALID_RESHADE))?;
    }
    Ok(())
}

pub(super) fn query_mode(input: &Value, protocol: Protocol) -> io::Result<MigotoMode> {
    // 私有只读查询兼容旧快照。实际会话总会交付已选择的加载器 ID。
    let selected = input.get("mode");
    match selected {
        Some(value) => {
            let mode: MigotoMode = serde_json::from_value(value.clone())?;
            // 适配协议共享代理主库，单独的适配配置仍只能由适配协议读取。
            let shared_proxy = protocol == Protocol::Proxy && mode.protocol() == Protocol::Adapter;
            if mode.protocol() != protocol && !shared_proxy {
                return Err(invalid(format!("加载器资源 {} 的协议与部署查询不匹配。", mode.folder())));
            }
            Ok(mode)
        }
        None if protocol == Protocol::Importer => super::registry::legacy_importer(),
        None => MigotoMode::for_protocol(protocol),
    }
}

// 请求没有目标目录或写入开关，预检不接受任何发布操作。
pub(crate) fn query(kind: &str, input: &Value) -> io::Result<Value> {
    let source = path(&input["source"]);
    let hash = &input["sha256"];
    match kind {
        "bridge" => bridge(source),
        "reshade" => {
            Ok(json!([managed(source, hash, (&query_mode(input, Protocol::Addon)?.definition().addon()?.host_library, INVALID_RESHADE))?]))
        }
        "adapter" => adapter(source, hash, query_mode(input, Protocol::Adapter)?),
        "projectbunny" => Ok(json!([project_bunny(source, hash, &query_mode(input, Protocol::Proxy)?.definition().proxy()?.library)?])),
        "overtone" => Ok(json!(overtone_files((source, path(&input["compiler"])), &input["pin"], query_mode(input, Protocol::Native)?)?)),
        _ => workspace_query(kind, input),
    }
}

fn workspace_query(kind: &str, input: &Value) -> io::Result<Value> {
    // 按项收集预检结果，不把某个插件的成功当作全部依赖可用。
    match kind {
        "layout" => layout(input, serde_json::from_value(input["workspace"].clone())?),
        "hidden" => Ok(json!(local_mods::hidden(path(&input["source"]))?)),
        "library" => overtone_library(input, query_mode(input, Protocol::Native)?),
        "addon" => addon::members(path(&input["source"]), &input["sha256"]),
        "core" => addon::core(input, query_mode(input, Protocol::Addon)?),
        _ => Err(invalid("未知的 3DMigoto 资源检查项。")),
    }
}
