//! DX12 发布的是经核对的资源引用；会话仍暂存自己的只读副本。

use super::{Importer, Options, deployment, invalid, ownership, packages};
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

const ROOT: &str = "dx12";
const RECEIPT: &str = "deployment.json";
const NOT_DEPLOYED: &str = "请在 3DMigoto 管理中为当前模式部署资源。";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    #[default]
    Dx11,
    Dx12,
    Zzmidx12,
    #[serde(rename = "wwmi-dx12")]
    WwmiDx12,
}

impl Mode {
    pub(super) const DX12: [Self; 3] = [Self::Dx12, Self::Zzmidx12, Self::WwmiDx12];

    pub(super) fn folder(self) -> &'static str {
        match self {
            Self::Dx11 => "dx11",
            Self::Dx12 => "dx12",
            Self::Zzmidx12 => "zzmidx12",
            Self::WwmiDx12 => "wwmi-dx12",
        }
    }
}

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
    migoto.map(|root| deployment::absent(local_child(root, ROOT.as_ref()))).transpose().map(Option::flatten)
}

pub(super) fn status(root: Option<&File>, task: Option<&str>) -> io::Result<Vec<Mode>> {
    // 只枚举登记的模式，任务容器里的未知目录不属于部署清单。
    let (Some(root), Some(task)) = (root, task) else { return Ok(Vec::new()) };
    let Some(parent) = deployment::absent(local_child(root, task.as_ref()))? else { return Ok(Vec::new()) };
    let mut modes = Vec::new();
    for mode in Mode::DX12 {
        let name = mode.folder();
        // 隔离后的重试也能从设置页发起；不需要正式目录仍然在位。
        if deployment::absent(local_child(&parent, name.as_ref()))?.is_some() || ownership::pending(&parent, name)? {
            modes.push(mode);
        }
    }
    Ok(modes)
}

fn backend_pin(importer: &Importer, mode: Mode) -> io::Result<Value> {
    let missing = || invalid("当前游戏未登记所选 DX12 模式。");
    if mode == Mode::WwmiDx12 {
        return importer.wwmi_dx12.as_ref().map(|pin| json!(pin)).ok_or_else(missing);
    }
    let pin = importer.dx12.as_ref().ok_or_else(&missing)?;
    // ZZMIDX12 必须有明确的适配器声明，不允许借普通 DX12 的参数启动。
    match mode {
        Mode::Dx12 => Ok(projectbunny_pin(json!(pin))),
        Mode::Zzmidx12 if pin.adapter.is_some() => Ok(json!(pin)),
        _ => Err(missing()),
    }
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
    if mode == Mode::WwmiDx12 {
        return wwmi_resources(data, choice, core_version);
    }
    projectbunny_resources(data, choice, mode)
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
    let source = match pin.package {
        Some(id) => packages::pinned_files(data, id, &pin.version)?.join("d3d12.dll"),
        None => PathBuf::from(options.dx12_library.as_deref().ok_or_else(|| invalid("请先保存 ProjectBunny d3d12.dll 路径。"))?),
    };
    let mut files = vec![("dx12Library", source)];
    if mode == Mode::Zzmidx12 {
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
    let data_root = task_cache::open_business_path(data)?;
    let pin = backend_pin(choice.0, mode)?;
    let files = resources(data, choice, (mode, core_version))?;
    let mut input = json!({"mode": mode, "dataDir": data, "taskId": task, "importer": choice.0.id,
        "options": {"executable": choice.1.executable}});
    // 验收和回执使用同一份模式专用钉选，避免发布与启动解释不同。
    let backend = if mode == Mode::WwmiDx12 { "wwmiDx12" } else { "dx12" };
    input[backend] = pin.clone();
    for (field, path) in &files {
        input[*field] = json!(path);
    }
    // 借现有工作器验收即将发布的正文；不用 Proton，不下载、不启动游戏。
    crate::server::game_launch::runtime::deploy_migoto(&input)?;
    let migoto = child(&data_root, "3DMigoto".as_ref())?;
    let parent = child(&child(&migoto, ROOT.as_ref())?, task.as_ref())?;
    // 私有暂存目录只保存链接和选择回执；双重发布不会覆盖已登记的模式。
    ownership::stage(&parent, mode.folder(), |ready| {
        for (field, path) in files {
            symlinkat(link_target(data, &path), ready, field)?;
        }
        let record = Receipt { task: task.into(), mode, importer: choice.0.id.clone(), pin, core_version: core_version.into() };
        // 冻结这次核心来源，启动不改用设置中新选择的缓存版本。
        task_cache::save(ready, RECEIPT.as_ref(), &record)
    })
}

pub(crate) fn load((data, task): (&Path, &str), mode: Mode, choice: Choice<'_>) -> io::Result<Map<String, Value>> {
    let directory = deployed_directory(data, (task, mode))?;
    let record = task_cache::load::<Receipt>(&directory, RECEIPT.as_ref())?.ok_or_else(|| invalid(NOT_DEPLOYED))?;
    record.verify((task, mode), choice.0)?;
    verified_links(&directory, data, resources(data, choice, (mode, &record.core_version))?)
}

fn deployed_directory(data: &Path, (task, mode): (&str, Mode)) -> io::Result<File> {
    // 逐层固定，任务目录与模式目录都不能由符号链接重定向。
    let directory = open_existing(data)
        .and_then(|root| local_child(&root, "3DMigoto".as_ref()))
        .and_then(|root| local_child(&root, ROOT.as_ref()))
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
    let data = task_cache::open_business_path(data)?;
    // 撤销不加载回执或检查下载缓存，归属由私有槽内的证明确定。
    let task_parent = || -> io::Result<Option<File>> {
        let migoto = deployment::absent(local_child(&data, "3DMigoto".as_ref()))?;
        let Some(root) = root(migoto.as_ref())? else { return Ok(None) };
        deployment::absent(local_child(&root, task.as_ref()))
    };
    if let Some(parent) = task_parent().map_err(|_| deployment::kept())? {
        deployment::remove_slot(&parent, mode.folder())?;
    }
    Ok(())
}
