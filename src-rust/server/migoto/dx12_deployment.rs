//! DX12 发布的是经核对的资源引用；会话仍暂存自己的只读副本。

use super::{Importer, MigotoMode as Mode, Options, artifacts, deployment, invalid, ownership, packages, sources::overtone};
use crate::server::migoto::Protocol;
use crate::server::{
    filesystem::open_existing,
    task_cache::{self, child, local_child},
};
use rustix::fs::{readlinkat, symlinkat};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

const NOT_DEPLOYED: &str = "请在「Mod 功能管理」中为当前模式部署资源。";

// 回执记录选择，不授权路径；加载时用活动登记重新解析已经部署的同一组引用。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    task: String,
    mode: Mode,
    importer: String,
    pin: Value,
    core_version: String,
}

type Choice<'a> = (&'a Importer, &'a Options);
type Links = Vec<(&'static str, PathBuf)>;

pub(super) fn root(migoto: Option<&File>) -> io::Result<Option<File>> {
    let mounted = &artifacts::storage()?.mounted;
    migoto.map(|root| deployment::absent(local_child(root, mounted.as_ref()))).transpose().map(Option::flatten)
}

pub(super) fn status(root: Option<&File>, task: Option<&str>) -> io::Result<Vec<Mode>> {
    // 只枚举登记的模式，任务容器里的未知目录不属于部署清单。
    let (Some(root), Some(task)) = (root, task) else { return Ok(Vec::new()) };
    let Some(parent) = deployment::absent(local_child(root, task.as_ref()))? else { return Ok(Vec::new()) };
    let mut modes = Vec::new();
    for mode in Mode::slotted()? {
        let name = mode.folder();
        // 隔离后的重试也能从设置页发起；不需要正式目录仍然在位。
        if deployment::absent(local_child(&parent, name.as_ref()))?.is_some() || ownership::pending(&parent, name)? {
            modes.push(mode);
        }
    }
    Ok(modes)
}

fn required_pin<T: Serialize>(pin: &Option<T>) -> io::Result<Value> {
    let value = pin.as_ref().ok_or_else(|| invalid("当前游戏未登记所选 DX12 模式。"))?;
    Ok(json!(value))
}

fn backend_pin(importer: &Importer, mode: Mode) -> io::Result<Value> {
    // 协议独立冻结依赖。适配器缺失时不能借普通 DX12 的参数启动。
    match mode.protocol() {
        Protocol::Native => {
            // 旧版手动部署缺少来源标记，提示撤销重部署，不再读取旧目录。
            let mut pin = required_pin(&importer.overtone)?;
            pin["package"] = json!(artifacts::native()?);
            Ok(pin)
        }
        Protocol::Addon => required_pin(&importer.wwmi_dx12),
        Protocol::Proxy => required_pin(&importer.dx12).map(projectbunny_pin),
        Protocol::Adapter => adapter_pin(importer),
        Protocol::Importer => Err(invalid("当前游戏未登记所选 DX12 模式。")),
    }
}

fn adapter_pin(importer: &Importer) -> io::Result<Value> {
    let pin = importer.dx12.as_ref().filter(|pin| pin.adapter.is_some()).ok_or_else(|| invalid("当前游戏未登记所选 DX12 模式。"))?;
    Ok(json!(pin))
}

fn projectbunny_pin(mut pin: Value) -> Value {
    // 单独更新 ZZMIDX12 不会让共享 ProjectBunny 的普通 DX12 部署失效。
    if let Some(fields) = pin.as_object_mut() {
        fields.retain(|field, _| field != "adapter");
    }
    pin
}

fn wwmi_core(data: &Path, (importer, options): Choice<'_>, version: &str) -> io::Result<PathBuf> {
    if !version.is_empty() {
        return packages::downloaded(data, &importer.id, version);
    }
    // 本地来源只在显式部署时选定，不借用另一模式的部署目录。
    let path = Path::new(&options.package_directory);
    if !path.is_absolute() {
        return Err(invalid("请选择已下载的 WWMI 核心或保存本地资源目录。"));
    }
    fs::canonicalize(path)
}

fn resources(data: &Path, choice: Choice<'_>, (mode, core_version): (Mode, &str)) -> io::Result<Links> {
    if mode.protocol() == Protocol::Native {
        return overtone_resources(data, choice.0);
    }
    if mode.protocol() == Protocol::Addon {
        return wwmi_resources(data, choice, core_version);
    }
    projectbunny_resources(data, choice, mode)
}

fn overtone_resources(data: &Path, importer: &Importer) -> io::Result<Links> {
    let pin = importer.overtone.as_ref().ok_or_else(overtone::unknown)?;
    let files = packages::pinned_files(data, artifacts::native()?, &pin.version)?;
    let mut links = vec![("overtoneFiles", files)];
    if let Some(config) = &pin.compiler {
        // 首次升级可能连来源目录都没有，明确提示所缺的组件。
        let root = packages::pinned_files(data, artifacts::compiler()?, &config.version).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => invalid("没有下载 Overtone 所需的 DirectX Shader Compiler，请先补齐编译器。"),
            _ => error,
        })?;
        links.push(("overtoneCompiler", root.join(artifacts::compiler_library()?)));
    }
    Ok(links)
}

fn wwmi_resources(data: &Path, choice: Choice<'_>, core_version: &str) -> io::Result<Links> {
    let pin = choice.0.wwmi_dx12.as_ref().ok_or_else(|| invalid("当前游戏未登记 WWMI-DX12 原版。"))?;
    // 原版与核心来源独立，选装 ReShade 依旧要通过当前清单的固定版本检查。
    let mut files = vec![("wwmiDx12Files", pin.files(data)?), ("wwmiCoreDirectory", wwmi_core(data, choice, core_version)?)];
    // 旧清单没登记 ReShade 时保留现有手动兼容路径，不制造托管链接。
    if let Some(reshade) = pin.reshade_library(data) {
        files.push(("reshadeLibrary", reshade?));
    }
    Ok(files)
}

fn projectbunny_resources(data: &Path, (importer, options): Choice<'_>, mode: Mode) -> io::Result<Links> {
    let pin = importer.dx12.as_ref().ok_or_else(|| invalid("当前游戏未登记 ProjectBunny。"))?;
    // 固定发行包一旦登记，就不允许手动路径掩盖其缺失或损坏。
    let source = match pin.package.as_deref() {
        Some(id) => packages::pinned_files(data, id, &pin.version)?.join(artifacts::proxy_library()?),
        None => PathBuf::from(options.dx12_library.as_deref().ok_or_else(|| invalid("请先保存已登记的代理库路径。"))?),
    };
    let mut files = vec![("dx12Library", source)];
    if mode.protocol() == Protocol::Adapter {
        // 专用模式的 INI 必须与当前登记的适配器匹配。
        let adapter = pin.adapter.as_ref().ok_or_else(|| invalid("当前游戏未登记 ZZMIDX12。"))?;
        files.push(("adapterIni", adapter.ini(data)?));
    }
    Ok(files)
}

fn link_target(data: &Path, path: &Path) -> PathBuf {
    // 四层目录使受管缓存链接可随整个数据根迁移；手动来源保持原绝对路径。
    path.strip_prefix(data).map_or_else(|_| path.to_path_buf(), |relative| Path::new("../../../..").join(relative))
}

pub(super) fn deploy((data, task): (&Path, &str), choice: Choice<'_>, (mode, core_version): (Mode, &str)) -> io::Result<()> {
    let layout = artifacts::storage()?;
    let data_root = task_cache::open_business_path(data)?;
    let pin = backend_pin(choice.0, mode)?;
    let files = resources(data, choice, (mode, core_version))?;
    let mut input = json!({"mode": mode, "dataDir": data, "taskId": task, "importer": choice.0.id,
        "options": {"executable": choice.1.executable}});
    // 验收和回执使用同一份模式专用钉选，避免发布与启动解释不同。
    input[&mode.definition().pin_field] = pin.clone();
    for (field, path) in &files {
        input[*field] = json!(path);
    }
    // 与会话共享同一份只读校验逻辑。成功后才发布引用和清单回执。
    super::runtime_files::verify(&input)?;
    let migoto = child(&data_root, layout.root.as_ref())?;
    let parent = child(&child(&migoto, layout.mounted.as_ref())?, task.as_ref())?;
    // 私有暂存目录只保存链接和选择回执；双重发布不会覆盖已登记的模式。
    ownership::stage(&parent, mode.folder(), |ready| {
        for (field, path) in files {
            symlinkat(link_target(data, &path), ready, field)?;
        }
        let record = Receipt { task: task.into(), mode, importer: choice.0.id.clone(), pin, core_version: core_version.into() };
        // 冻结这次核心来源，启动不改用设置中新选择的缓存版本。
        task_cache::save(ready, layout.deployment_receipt.as_ref(), &record)
    })
}

pub(crate) fn load((data, task): (&Path, &str), mode: Mode, choice: Choice<'_>) -> io::Result<Map<String, Value>> {
    let (directory, record) = registered((data, task), mode, choice.0)?;
    verified_links(&directory, data, resources(data, choice, (mode, &record.core_version))?)
}

// 展示只对比登记和回执，依赖正文及链接是否就绪仍由预检核对。
pub(super) fn stale((data, task): (&Path, Option<&str>), importer: &Importer, modes: &[Mode]) -> Vec<Mode> {
    let Some(task) = task else { return Vec::new() };
    modes.iter().copied().filter(|mode| registered((data, task), *mode, importer).is_err()).collect()
}

fn registered((data, task): (&Path, &str), mode: Mode, importer: &Importer) -> io::Result<(File, Receipt)> {
    let directory = deployed_directory(data, (task, mode))?;
    let name = &artifacts::storage()?.deployment_receipt;
    let record = task_cache::load::<Receipt>(&directory, name.as_ref())?.ok_or_else(|| invalid(NOT_DEPLOYED))?;
    record.verify((task, mode), importer)?;
    Ok((directory, record))
}

fn deployed_directory(data: &Path, (task, mode): (&str, Mode)) -> io::Result<File> {
    // 逐层固定，任务目录与模式目录都不能由符号链接重定向。
    let layout = artifacts::storage()?;
    let directory = open_existing(data)
        .and_then(|root| local_child(&root, layout.root.as_ref()))
        .and_then(|root| local_child(&root, layout.mounted.as_ref()))
        .and_then(|root| local_child(&root, task.as_ref()))
        .and_then(|parent| local_child(&parent, mode.folder().as_ref()));
    deployment::absent(directory)?.ok_or_else(|| invalid(NOT_DEPLOYED))
}

impl Receipt {
    fn verify(&self, (task, mode): (&str, Mode), importer: &Importer) -> io::Result<()> {
        // 先核对任务、模式与导入器，再读取当前清单的钉选。
        if (self.task.as_str(), self.mode, self.importer.as_str()) != (task, mode, importer.id.as_str())
            || self.pin != backend_pin(importer, mode)?
        {
            return Err(invalid("3DMigoto 部署与当前登记不符，请取消后重新部署。"));
        }
        Ok(())
    }
}

fn verified_links(directory: &File, data: &Path, links: Links) -> io::Result<Map<String, Value>> {
    let mut fields = Map::new();
    for (field, path) in links {
        // 检查链接本身，不把可能被替换的目标直接交给工作器。
        let expected = link_target(data, &path);
        if readlinkat(directory, field, Vec::new())?.as_bytes() != expected.as_os_str().as_encoded_bytes() {
            return Err(invalid("3DMigoto 部署资源引用已改变，请取消后重新部署。"));
        }
        // 工作器只接收从可信来源重建的路径，绝不使用链接的原始字节。
        fields.insert(field.to_owned(), json!(path));
    }
    Ok(fields)
}

pub(super) fn undeploy(data: &Path, task: &str, mode: Mode) -> io::Result<()> {
    // 布局本身损坏时保留具体诊断，不能伪装成旧部署缺乏归属证据。
    artifacts::storage()?;
    let data = task_cache::open_business_path(data)?;
    // 撤销不加载回执或检查下载缓存，归属由私有槽内的证明确定。
    let task_parent = || -> io::Result<Option<File>> {
        let migoto = deployment::local_root(&data)?;
        let Some(root) = root(migoto.as_ref())? else { return Ok(None) };
        deployment::absent(local_child(&root, task.as_ref()))
    };
    if let Some(parent) = task_parent().map_err(|_| deployment::kept())? {
        deployment::remove_slot(&parent, mode.folder())?;
    }
    Ok(())
}
