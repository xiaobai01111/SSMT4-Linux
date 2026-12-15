//! DX11 仅在已登记任务的独占暂存区构建。发布和撤销都由 ownership 负责。
mod libraries;
mod receipt;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::signed;

use super::{
    MigotoMode, Protocol,
    artifacts::{importer_layout, storage},
    deploy::Versions,
    deployment, invalid, ownership, packages,
};
use crate::server::{
    filesystem::{FileMark, descriptor, open_existing},
    game_install::layout::task_path,
    task_cache::{self, child, local_child},
};
use rustix::fs::{readlinkat, symlinkat};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

// 部署请求只选择版本，这三条来源均由后端根据已保存配置解析。
pub(super) struct Sources<'a> {
    pub importer: PathBuf,
    pub library: PathBuf,
    pub bridge: &'a Path,
}

fn redeploy(message: impl std::fmt::Display) -> io::Error {
    invalid(format!("{message} 请在「XXMI 管理」中撤销旧部署后重新部署。"))
}

// 链接按最终部署位置计算；安装根整体迁移后仍然只指向当前任务。
fn links(task: &str, mode: MigotoMode) -> io::Result<[(&'static str, PathBuf); 2]> {
    let layout = mode.workspace().layout()?;
    let target = task_path(Path::new("../../.."), task);
    // 链接入口名属于导入器协议，链接目标由同一份注册工作区决定。
    let importer = importer_layout()?;
    Ok([(&importer.mods, target.join(&layout.mods)), (&importer.shaders, target.join(&layout.shaders))])
}

// 会话不能静默重建或改指玩家已经调整的入口。
fn check_links(directory: &File, (task, mode): (&str, MigotoMode)) -> io::Result<()> {
    for (name, expected) in links(task, mode)? {
        let actual = readlinkat(directory, name, Vec::new());
        if !actual.is_ok_and(|link| link.as_bytes() == expected.as_os_str().as_encoded_bytes()) {
            return Err(redeploy(format!("3DMigoto 导入器中的 {name} 未指向当前 DX11 工作区。")));
        }
    }
    Ok(())
}

fn excluded(layout: &super::artifacts::ImporterLayout, path: &str) -> bool {
    // 用户目录和已签名 DLL 有独立来源。禁止包内的启动前删除指令进入新部署。
    [&layout.mods, &layout.shaders].into_iter().chain(&layout.excluded).chain(&layout.libraries).any(|name| name.eq_ignore_ascii_case(path))
}

fn importer_files(source: &File, importer: &File, installed: &mut Vec<String>) -> io::Result<()> {
    let layout = importer_layout()?;
    let destination = FileMark::capture(importer)?.identity;
    ownership::walk(source, |path, file| {
        if excluded(layout, path) {
            return Ok(false);
        }
        let meta = file.metadata()?;
        let target = descriptor(importer).join(path);
        // 只进入已经固定的原始目录。选择数据根作为导入源时也不能递归复制暂存区。
        if meta.is_dir() && FileMark::capture(file)?.identity != destination {
            fs::create_dir(target)?;
            return Ok(true);
        }
        if !meta.is_file() {
            return Err(invalid("导入器资源包不能包含链接、特殊文件或部署目录。"));
        }
        // 用枚举时固定的对象作为输入，目录外同名替换不会改变复制内容。
        let mut input = File::open(descriptor(file))?;
        io::copy(&mut input, &mut File::create_new(target)?)?;
        installed.push(format!("{}/{path}", layout.folder));
        Ok(false)
    })?;
    local_child(importer, layout.core.as_ref())?;
    libraries::required(importer, &layout.config).map(drop)
}

fn build(ready: &File, (task, mode): (&str, MigotoMode), sources: Sources<'_>) -> io::Result<Vec<String>> {
    let layout = importer_layout()?;
    let storage = storage()?;
    let importer = child(ready, layout.folder.as_ref())?;
    let library = child(ready, layout.library_folder.as_ref())?;
    let mut installed = vec![storage.deployment_receipt.clone(), storage.direct_bridge.clone()];
    // 本地来源的根可以是别名。只接受同一真实目录下的配置和核心。
    let source = open_existing(&sources.importer.canonicalize()?)?;
    importer_files(&source, &importer, &mut installed)?;
    libraries::install(&sources.library, (&library, &importer), &mut installed)?;
    let mut bridge = super::runtime_files::open(sources.bridge, "部署缺少有效的桥接器程序。")?;
    io::copy(&mut bridge, &mut File::create_new(descriptor(ready).join(&storage.direct_bridge))?)?;
    // 工作区由持有任务句柄的部署入口提前准备，此处不再解析玩家目录。
    for (name, target) in links(task, mode)? {
        symlinkat(target, &importer, name)?;
        installed.push(format!("{}/{name}", layout.folder));
    }
    installed.sort();
    Ok(installed)
}

pub(super) fn install(
    data: &Path,
    (task, mode): (&str, MigotoMode),
    (sources, id, versions): (Sources<'_>, &str, &Versions),
) -> io::Result<()> {
    let layout = storage()?;
    let parent = child(&task_cache::open_business_path(data)?, layout.root.as_ref())?;
    ownership::stage(&parent, task, |ready| {
        let installed = build(ready, (task, mode), sources)?;
        // 只登记本次独占写入的文件及链接本身，禁止通过枚举工作区推断归属。
        let record = json!({"version":1,"importerId":id,"loader":mode,"packages":versions,"installed":installed,"bridgeOutputs":[]});
        task_cache::save(ready, layout.deployment_receipt.as_ref(), &record)
    })
}

// 检查 Bridge 与检查库可以单独报告，不要求另一项先通过。
fn deployed(data: &Path, task: &str) -> io::Result<File> {
    let dir = deployment::require_dx11(data, task)?;
    libraries::required(&dir, &storage()?.direct_bridge)?;
    Ok(dir)
}

fn verify(dir: &File, (task, id, mode): (&str, &str, MigotoMode), repair: bool) -> io::Result<Value> {
    // 回执身份不匹配时拒绝读取或修复其它导入器的库。
    let record = receipt::read(dir, id, mode)?;
    let importer = local_child(dir, importer_layout()?.folder.as_ref())?;
    check_links(&importer, (task, mode))?;
    let verified = libraries::inspect(dir, &importer).map_err(redeploy)?;
    // 预检只报告缺失，启动才允许按已验证的旧记录补齐。
    if repair {
        receipt::migrate(dir, record, (&importer, &verified))?;
    } else if !verified.missing.is_empty() {
        return Err(redeploy(format!("3DMigoto 私有运行库缺少已签名副本：{}。", verified.missing.join("、"))));
    }
    Ok(verified.signatures)
}

// 只有从数据库取得游戏租约的真实启动才可补齐旧回执已登记的库。
pub(crate) fn prepare(data: &Path, (task, id, mode): (&str, &str, MigotoMode)) -> io::Result<()> {
    verify(&deployed(data, task)?, (task, id, mode), true).map(drop)
}

pub(crate) fn check(input: &Value) -> io::Result<Value> {
    let data = Path::new(input["dataDir"].as_str().unwrap_or_default());
    let Ok(task) = super::runtime_files::task_id(input) else {
        return Err(invalid("请先在「Mod 功能管理」的「XXMI 管理」中部署当前游戏的 DX11 资源。"));
    };
    let importer = input["importer"].as_str().unwrap_or_default();
    let mode = super::runtime_files::query_mode(input, Protocol::Importer)?;
    // 预检按项报告，前置脚本结束后再核对实际交给 Bridge 的副本。
    match input["kind"].as_str() {
        Some("bridge") => {
            deployed(data, task)?;
            let layout = storage()?;
            Ok(json!(data.join(&layout.root).join(task).join(&layout.direct_bridge)))
        }
        Some("libraries") => verify(&deployment::require_dx11(data, task)?, (task, importer, mode), false),
        Some("launch") => verify(&deployed(data, task)?, (task, importer, mode), false),
        _ => Err(invalid("未知的 DX11 检查项。")),
    }
}
