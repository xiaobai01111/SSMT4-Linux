//! 每款游戏独立管理启用目录和禁用目录。动作用安装任务与游戏租约确定写入边界。

pub(super) mod assets;
pub(super) mod declarations;
pub(super) mod folder;
mod layout;
pub(super) mod overtone;
mod registration;
mod request;

pub(crate) use layout::ModWorkspace;
pub(super) use layout::hidden;
use layout::{ROOT, SUFFIX, package_leaf};
pub(super) use request::run;

use super::{MigotoMode, Protocol, invalid, mod_files};
use crate::server::{
    filesystem::{UserDirs, clear_directory, descriptor, open_existing, remove_held_dir},
    game_install::{archive, guard, manifest::ArchiveFormat},
    task_cache,
};
use registration::{registered_workspace, registered_workspace_with, workspace};
use request::{FolderImport, WorkspaceTarget, read_request};
use rusqlite::Connection;
use rustix::fs::{FileType, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::MetadataExt;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

pub(crate) const BODY_CONFLICT: &str = "MOD_WORKSPACE_BODY_CONFLICT";
const RECEIPT: &str = ".ssmt4-mod.json";

// 缺失目录可以安全视为空；链接、挂载和权限问题不能视作未安装。
fn optional(result: io::Result<File>) -> io::Result<Option<File>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

struct Roots {
    // 列表可在尚未导入时读取，不凭查询创建目录或迁移已有文件。
    active: Option<File>,
    inactive: Option<File>,
    layout: &'static declarations::WorkspaceLayout,
}

impl Roots {
    fn resolve(task: &File, api: ModWorkspace, prepare: bool) -> io::Result<Self> {
        let layout = api.layout()?;
        let active = layout.active(task, prepare)?;
        // 禁用仓必须从同一次固定的 Mods 目录打开，避免路径替换后读到另一份目录。
        let disabled = layout.names()?.disabled;
        let inactive = active.as_ref().map(|parent| layout::child(parent, disabled, prepare)).transpose()?.flatten();
        Ok(Self { active, inactive, layout })
    }

    fn ordered(&self) -> [(&str, Option<&File>); 2] {
        [(&self.layout.mods, self.active.as_ref()), (&self.layout.disabled, self.inactive.as_ref())]
    }

    fn required(&self, index: usize) -> io::Result<&File> {
        // 写操作已准备工作区；缺目录说明不能借旧根或现有正文继续操作。
        self.ordered()[index].1.ok_or_else(|| invalid("Mod 工作区尚未准备。"))
    }
}

/// 启动和显式部署只借现有连接，预览与验收不创建或迁移资源目录。
pub(crate) fn mode_workspace(db: &Connection, target: (&str, &str), mode: MigotoMode) -> io::Result<File> {
    let task = registered_workspace_with(db, (&UserDirs::current()?.data_dir(), target))?
        .ok_or_else(|| invalid("游戏任务已变化，请刷新 Mod 页面。"))?;
    if mode.protocol() != Protocol::Native {
        Roots::resolve(&task, mode.workspace(), false)?;
    }
    Ok(task)
}

pub(crate) fn prepare_workspace(task: &File, mode: MigotoMode) -> io::Result<()> {
    if mode.protocol() == Protocol::Native {
        // 原生库自行保存搭配和开关，不扫描、移动或转换现有的 DX12/Mods。
        return Ok(());
    }
    Roots::resolve(task, mode.workspace(), true).map(drop)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: String,
    name: String,
    // 原有收据仍可管理，但不能证明某个下载中心任务已经完成发布。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job_id: Option<i64>,
}

impl Receipt {
    fn local(name: &str) -> Self {
        Self { id: uuid::Uuid::new_v4().simple().to_string(), name: name.to_owned(), job_id: None }
    }

    fn publish(
        self,
        (target, enabled): (&File, bool),
        fill: impl FnOnce(&File) -> io::Result<()>,
        begin_install: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        // 暂存与正式叶名在同一卷；浏览和启动不会读到暂存目录。
        let stage = tempfile::Builder::new().prefix(".mod-stage-").tempdir_in(descriptor(target))?;
        let leaf = stage.path().file_name().ok_or_else(|| invalid("Mod 暂存目录缺少名称。"))?;
        let directory = task_cache::local_child(target, leaf)?;
        fill(&directory)?;
        if !mod_files::contains_mod(&directory)? {
            return Err(invalid("包内没有可识别的 3DMigoto Mod INI。"));
        }
        // 内容验证后才写受管收据；中心拒绝提交时由暂存目录所有者清理。
        task_cache::save(&directory, RECEIPT.as_ref(), &self)?;
        begin_install()?;
        // 无覆盖改名是发布边界，不能用已准备的新正文替换其他程序安装的副本。
        renameat_with(target, leaf, target, package_leaf(&self.id, enabled).as_str(), RenameFlags::NOREPLACE)?;
        target.sync_all()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    name: String,
    relative_path: String,
    enabled: bool,
    actionable: bool,
}

struct Copy {
    root: usize,
    leaf: String,
    directory: Option<File>,
}
struct Package {
    entry: Entry,
    copies: Vec<Copy>,
}

// 禁用仓只接受恰好一个后缀。剥离一次后仍是禁用名的条目由排除规则挡住。
fn logical_name(name: &str, enabled: bool) -> Option<&str> {
    let base = if enabled { name } else { name.strip_suffix(SUFFIX)? };
    (!base.is_empty() && !mod_files::excluded(base)).then_some(base)
}

fn identify(root: &File, name: &str, (state, enabled): (&str, bool)) -> io::Result<Option<(Entry, Option<File>)>> {
    // 只从已固定父目录辨认叶名，扫描遇到外来类型时不跟入。
    let Some(logical) = logical_name(name, enabled) else { return Ok(None) };
    let (directory, receipt) = match mod_files::entry_type(root, name.as_ref())? {
        FileType::Directory => {
            let dir = task_cache::local_child(root, name.as_ref())?;
            // 用户手放的目录也能列出，但只有名称吻合的收据才能标记为托管包。
            let receipt = task_cache::load::<Receipt>(&dir, RECEIPT.as_ref())?.filter(|receipt| receipt.id == logical);
            if receipt.is_none() && !mod_files::contains_mod(&dir)? {
                return Ok(None);
            }
            (Some(dir), receipt)
        }
        // 散放的 INI 没有独立目录，只允许查看。
        FileType::RegularFile if enabled && mod_files::is_mod_ini(root, name.as_ref())? => (None, None),
        _ => return Ok(None),
    };
    let entry = describe((logical, state, enabled), directory.as_ref(), receipt)?;
    Ok(Some((entry, directory)))
}

fn describe((name, state, enabled): (&str, &str, bool), directory: Option<&File>, receipt: Option<Receipt>) -> io::Result<Entry> {
    // 路径决定启停，收据只决定显示名称和跨目录身份，不能覆盖真实状态。
    let relative_path = format!("{state}/{}", package_leaf(name, enabled));
    let (id, name) = match receipt {
        Some(receipt) => (format!("package:{}", receipt.id), receipt.name),
        None => (direct_id(name, directory, enabled)?, name.to_owned()),
    };
    Ok(Entry { id, name, relative_path, enabled, actionable: directory.is_some() })
}

fn direct_id(name: &str, directory: Option<&File>, enabled: bool) -> io::Result<String> {
    // 未登记的目录按 inode 区分，后来占用同名路径的包不能继承旧选择。
    let Some(dir) = directory else {
        return Ok(format!("ini:{enabled}:{name}"));
    };
    let stat = dir.metadata()?;
    Ok(format!("direct:{}:{}:{name}", stat.dev(), stat.ino()))
}

fn scan_root(root: &File, (index, state): (usize, &str), found: &mut BTreeMap<String, Package>) -> io::Result<()> {
    // 对无法往返编码的叶名不创建界面身份，原件仍留在磁盘上。
    for entry in fs::read_dir(descriptor(root))? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        let Some((entry, directory)) = identify(root, &name, (state, index == 0))? else {
            continue;
        };
        // 相同收据能合并两个状态；手放的同名文件夹没法自动证明是同一个包。
        let package = found.entry(entry.id.clone()).or_insert_with(|| Package { entry, copies: Vec::new() });
        package.copies.push(Copy { root: index, leaf: name, directory });
    }
    Ok(())
}

fn scan(roots: &Roots) -> io::Result<BTreeMap<String, Package>> {
    // 两份副本必须在同一轮扫描合并，写入口才能拒绝可能覆盖的启停操作。
    let mut found = BTreeMap::new();
    for (index, (state, root)) in roots.ordered().into_iter().enumerate() {
        if let Some(root) = root {
            scan_root(root, (index, state), &mut found)?;
        }
    }
    Ok(found)
}

// 从界面传来的操作只能引用服务端本次扫描仍看到的项目。
#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Action {
    Enable,
    Disable,
    Uninstall,
}

fn change(roots: &Roots, package: Package, action: Action) -> io::Result<()> {
    if action == Action::Uninstall {
        return uninstall(roots, package.copies);
    }
    let enabled = action == Action::Enable;
    if package.entry.enabled == enabled {
        return Ok(());
    }
    let source = roots.required(usize::from(enabled))?;
    let target = roots.required(usize::from(!enabled))?;
    // 两份同名目录可能含不同版本，不能选择一份覆盖另一份。
    let [copy] = package.copies.as_slice() else {
        return Err(invalid("两个目录都有该 Mod，请先卸载；不会覆盖任何副本。"));
    };
    let leaf = copy.leaf.as_str();
    let base = if enabled { leaf.strip_suffix(SUFFIX).ok_or_else(|| invalid("禁用 Mod 名称无效。"))? } else { leaf };
    let destination = package_leaf(base, enabled);
    // 原子改名保留包内文件及目录身份，随后同步源、目标两个父目录。
    renameat_with(source, leaf, target, destination.as_str(), RenameFlags::NOREPLACE)?;
    source.sync_all()?;
    target.sync_all()
}

fn uninstall(roots: &Roots, copies: Vec<Copy>) -> io::Result<()> {
    // 只删除固定目录描述符下的正文；移除叶名之前还要复核目录身份。
    for copy in copies {
        let directory = copy.directory.ok_or_else(|| invalid("散装 INI 的附属文件归属不明。"))?;
        let root = roots.required(copy.root)?;
        clear_directory(&directory)?;
        remove_held_dir(root, copy.leaf.as_str(), &directory)?;
        root.sync_all()?;
    }
    Ok(())
}

fn apply(roots: &Roots, mut found: BTreeMap<String, Package>, (ids, action): (Vec<String>, Action)) -> io::Result<()> {
    // 先验证整组选中项仍存在。操作错误时界面重新盘点磁盘上的真实状态。
    let selected = ids
        .into_iter()
        .map(|id| {
            let package = found.remove(&id).filter(|package| package.entry.actionable);
            package.ok_or_else(|| invalid("Mod 清单已变化，请刷新后重试。"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    for package in selected {
        change(roots, package, action)?;
    }
    Ok(())
}

fn local_archive(path: &Path) -> io::Result<(archive::Volume, ArchiveFormat)> {
    // 归档的网络来源与本地导入不同；这里的读权限来自选择器。
    // 文件由宿主选择器提供。对话框返回后重新打开，不信任扩展名以外的任何声明。
    let name = path.file_name().and_then(OsStr::to_str).ok_or_else(|| invalid("Mod 压缩包名称无效。"))?;
    let format = super::gamebanana::archive_format(name).ok_or_else(|| invalid("不支持此 Mod 压缩格式。"))?;
    let parent = path.parent().ok_or_else(|| invalid("Mod 压缩包缺少目录。"))?;
    let source = open_existing(parent)?;
    let file = task_cache::open_record(&source, name.as_ref())?.ok_or_else(|| invalid("Mod 压缩包已移动。"))?;
    let length = file.metadata()?.len();
    Ok((archive::Volume { file, length, name: name.to_owned() }, format))
}

pub(super) fn install_archive(
    (game, task, api): (&str, &str, ModWorkspace),
    package: ArchivePackage,
    begin_install: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    // 下载完成后才拿运行租约；复核安装代次与发布都在同一租约下。
    UserDirs::current()?.open_config_root()?;
    let _lease = guard::game(game)?;
    let roots = Roots::resolve(&workspace((game, task), api)?, api, true)?;
    package.publish(&roots, begin_install)
}

pub(super) fn archive_published((game, task, api): (&str, &str, ModWorkspace), id: &str, job_id: i64) -> io::Result<bool> {
    // 恢复只核对原任务和本地收据，不重新查询站点或读取凭据。
    let Some(workspace) = registered_workspace((game, task), &UserDirs::current()?.data_dir())? else {
        return Ok(false);
    };
    has_archive_receipt(&Roots::resolve(&workspace, api, false)?, id, job_id)
}

fn has_archive_receipt(roots: &Roots, id: &str, job_id: i64) -> io::Result<bool> {
    // 发布后用户可以移动到另一状态，恢复不能只检查默认禁用目录。
    for (index, (_, root)) in roots.ordered().into_iter().enumerate() {
        let Some(root) = root else {
            continue;
        };
        let Some(package) = optional(task_cache::local_child(root, package_leaf(id, index == 0).as_ref()))? else {
            continue;
        };
        let receipt = task_cache::load::<Receipt>(&package, RECEIPT.as_ref())?;
        if receipt.is_some_and(|receipt| receipt.id == id && receipt.job_id == Some(job_id)) {
            return Ok(true);
        }
    }
    Ok(false)
}

// 压缩介质和本地收据一并移交；解包前不会在正式目录留下占位条目。
pub(super) struct ArchivePackage {
    receipt: Receipt,
    media: (archive::Volume, ArchiveFormat),
}

impl ArchivePackage {
    pub(super) fn downloaded((id, name, job_id): (String, String, i64), media: (archive::Volume, ArchiveFormat)) -> Self {
        // 作业编号用于发布恢复，站点附件编号仍是本地启停、卸载使用的包身份。
        Self { receipt: Receipt { id, name, job_id: Some(job_id) }, media }
    }

    fn publish(self, roots: &Roots, begin_install: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        // 启用与禁用两侧均不覆盖同一附件；重复下载不进入发布阶段。
        for (index, (_, root)) in roots.ordered().into_iter().enumerate() {
            let Some(root) = root else {
                continue;
            };
            if optional(task_cache::local_child(root, package_leaf(&self.receipt.id, index == 0).as_ref()))?.is_some() {
                return Err(invalid("此 Mod 附件已安装，请先卸载已安装的副本。"));
            }
        }
        let target = roots.required(1)?;
        // 首次安装默认禁用，直到用户确认开启才进入游戏读取的目录。
        self.receipt.publish((target, false), |stage| archive::extract_mod(self.media, stage), begin_install)
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Operation {
    List {},
    Change {
        #[serde(deserialize_with = "selected_ids")]
        ids: Vec<String>,
        action: Action,
    },
    Import(FolderImport),
    ImportArchive {
        path: String,
    },
}

// ID 按原窗口的 UTF-16 长度预算。一次变更必须明确选择至少一个条目。
fn selected_ids<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Vec<String>, D::Error> {
    let ids = Vec::<String>::deserialize(decoder)?;
    if ids.is_empty() || ids.iter().any(|id| id.encode_utf16().count() > 512) {
        return Err(serde::de::Error::custom("Mod 选择无效。"));
    }
    Ok(ids)
}

impl Operation {
    fn apply(self, task: &File, api: ModWorkspace) -> io::Result<Roots> {
        // 目录始终使用同一个已核验的任务句柄。只有文件夹导入需要读取启用偏好。
        match self {
            Self::List {} => Roots::resolve(task, api, false),
            Self::Change { ids, action } => {
                let roots = Roots::resolve(task, api, true)?;
                apply(&roots, scan(&roots)?, (ids, action))?;
                Ok(roots)
            }
            Self::Import(source) => folder::import((task, api), Path::new(&source.path), || {
                let (session, origin) = source.context()?;
                crate::server::metadata::browser::auto_enable_on_import(session, origin)
            }),
            Self::ImportArchive { path } => {
                let roots = Roots::resolve(task, api, true)?;
                let (media, format) = local_archive(Path::new(&path))?;
                let package = ArchivePackage { receipt: Receipt::local(&media.name), media: (media, format) };
                package.publish(&roots, || Ok(()))?;
                Ok(roots)
            }
        }
    }
}

fn run_common((game, task, api): (&str, &str, ModWorkspace), operation: Operation, out: impl Write) -> io::Result<()> {
    // 档案已退出时在访问工作区之前拒绝导入，不能改用默认偏好。
    if let Operation::Import(source) = &operation {
        source.context()?;
    }
    // 查询只读，写命令持有租约直到序列化同一次扫描的最新状态。
    let writes = !matches!(operation, Operation::List {});
    let _layout = writes.then(crate::server::filesystem::locations::writer_session).transpose()?;
    if writes {
        UserDirs::current()?.open_config_root()?;
    }
    let _lease = writes.then(|| guard::game(game)).transpose()?;
    let directory = workspace((game, task), api)?;
    let roots = operation.apply(&directory, api)?;
    let entries: Vec<_> = scan(&roots)?.into_values().map(|package| package.entry).collect();
    serde_json::to_writer(out, &entries).map_err(io::Error::from)
}

#[cfg(test)]
mod tests;
