//! 每款游戏独立管理启用目录和禁用目录。动作用安装任务与游戏租约确定写入边界。

pub(super) mod folder;

use super::{importers, invalid, mod_files};
use crate::server::{
    database,
    filesystem::{UserDirs, clear_directory, descriptor, open_existing, remove_held_dir},
    game_install::{archive, guard, imports, layout, manifest::ArchiveFormat, registry},
    task_cache,
};
use rustix::fs::{FileType, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::os::unix::fs::MetadataExt;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

pub(super) const ACTIVE: &str = "Mod";
pub(super) const INACTIVE: &str = ".Mod";
const LEGACY: &str = "Mods";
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
    active_name: &'static str,
}

impl Roots {
    fn resolve(task: &File, prepare: bool) -> io::Result<Self> {
        // 两种根名并存时没有可靠的优先级；不要让操作悄悄忽略其中一份数据。
        let active = optional(task_cache::local_child(task, ACTIVE.as_ref()))?;
        let legacy = optional(task_cache::local_child(task, LEGACY.as_ref()))?;
        if active.is_some() && legacy.is_some() {
            return Err(invalid("Mod 和旧 Mods 同时存在；请先整理目录，程序不会自动合并。"));
        }
        if !prepare {
            let active_name = if legacy.is_some() { LEGACY } else { ACTIVE };
            let inactive = optional(task_cache::local_child(task, INACTIVE.as_ref()))?;
            return Ok(Self { active: active.or(legacy), inactive, active_name });
        }
        let inactive = task_cache::child(task, INACTIVE.as_ref())?;
        // 同卷无覆盖改名保留全部旧数据及相对路径，且不会把散装资源自动归为某个包。
        if legacy.is_some() {
            renameat_with(task, LEGACY, task, ACTIVE, RenameFlags::NOREPLACE)?;
            task.sync_all()?;
        }
        let active = task_cache::child(task, ACTIVE.as_ref())?;
        Ok(Self { active: Some(active), inactive: Some(inactive), active_name: ACTIVE })
    }

    // 扫描下标也被写操作用作同批根标识，两个状态的次序不能交换。
    fn ordered(&self) -> [(&str, Option<&File>); 2] {
        [(self.active_name, self.active.as_ref()), (INACTIVE, self.inactive.as_ref())]
    }

    fn required(&self, index: usize) -> io::Result<&File> {
        self.ordered()[index].1.ok_or_else(|| invalid("Mod 工作区尚未准备。"))
    }
}

pub(super) fn prepare_workspace(task_id: &str) -> io::Result<()> {
    // 仅由持有游戏租约的部署或启动路径调用；预览不触碰磁盘。
    let task = task_cache::local_child(&layout::game_root()?, task_id.as_ref())?;
    Roots::resolve(&task, true).map(drop)
}

pub(crate) fn prepare_launch(snapshot: Option<&serde_json::Value>) -> io::Result<()> {
    // 普通启动不会碰 Mod 树；预览不经过工作区准备入口。
    let task = snapshot.and_then(|value| value["taskId"].as_str());
    task.map_or(Ok(()), prepare_workspace)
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
        target: &File,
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
        renameat_with(target, leaf, target, self.id.as_str(), RenameFlags::NOREPLACE)?;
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

fn identify(root: &File, name: &str, state: &str) -> io::Result<Option<(Entry, Option<File>)>> {
    // 只从已固定父目录辨认叶名，扫描遇到外来类型时不跟入。
    let mut directory = None;
    let mut receipt = None;
    match mod_files::entry_type(root, name.as_ref())? {
        FileType::Directory => {
            let dir = task_cache::local_child(root, name.as_ref())?;
            receipt = task_cache::load::<Receipt>(&dir, RECEIPT.as_ref())?.filter(|receipt| receipt.id == name);
            if receipt.is_none() && !mod_files::contains_mod(&dir)? {
                return Ok(None);
            }
            directory = Some(dir);
        }
        FileType::RegularFile if mod_files::is_mod_ini(root, name.as_ref())? => (),
        _ => return Ok(None),
    }
    let entry = describe((name, state), directory.as_ref(), receipt)?;
    Ok(Some((entry, directory)))
}

fn describe((name, state): (&str, &str), directory: Option<&File>, receipt: Option<Receipt>) -> io::Result<Entry> {
    // 路径决定启停，收据只决定显示名称和跨目录身份，不能覆盖真实状态。
    let enabled = state != INACTIVE;
    let relative_path = format!("{state}/{name}");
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
        if mod_files::excluded(&name) {
            continue;
        }
        let Some((entry, directory)) = identify(root, &name, state)? else {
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
    let moved = renameat_with(source, leaf, target, leaf, RenameFlags::NOREPLACE);
    moved?;
    source.sync_all()?;
    target.sync_all()
}

fn uninstall(roots: &Roots, copies: Vec<Copy>) -> io::Result<()> {
    // 只删除固定目录描述符下的正文；移除叶名之前还要复核目录身份。
    for copy in copies {
        let directory = copy.directory.ok_or_else(|| invalid("散装 INI 的附属文件归属不明。"))?;
        let root = roots.required(copy.root)?;
        let cleared = clear_directory(&directory);
        cleared?;
        let removed = remove_held_dir(root, copy.leaf.as_str(), &directory);
        removed?;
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

fn import_folder(roots: &Roots, source: &Path, enabled: bool) -> io::Result<()> {
    let name = source.file_name().and_then(OsStr::to_str).ok_or_else(|| invalid("Mod 文件夹名称无效。"))?;
    let source = open_existing(source)?;
    let target = roots.required(usize::from(!enabled))?;
    // 不能把暂存目标放在导入源里面，否则复制会遍历自己的输出。
    if fs::read_link(descriptor(target))?.starts_with(fs::read_link(descriptor(&source))?) {
        return Err(invalid("请选择单个 Mod 文件夹，而不是其存储目录。"));
    }
    Receipt::local(name).publish(target, |stage| mod_files::copy_package(&source, stage), || Ok(()))
}

fn import_archive(roots: &Roots, path: &Path) -> io::Result<()> {
    // 归档的网络来源与本地导入不同；这里的读权限来自选择器。
    // 文件由宿主选择器提供。对话框返回后重新打开，不信任扩展名以外的任何声明。
    let name = path.file_name().and_then(OsStr::to_str).ok_or_else(|| invalid("Mod 压缩包名称无效。"))?;
    let format = super::gamebanana::archive_format(name).ok_or_else(|| invalid("不支持此 Mod 压缩格式。"))?;
    let parent = path.parent().ok_or_else(|| invalid("Mod 压缩包缺少目录。"))?;
    let source = open_existing(parent)?;
    let file = task_cache::open_record(&source, name.as_ref())?.ok_or_else(|| invalid("Mod 压缩包已移动。"))?;
    let length = file.metadata()?.len();
    let media = archive::Volume { file, length, name: name.to_owned() };
    ArchivePackage { receipt: Receipt::local(name), media: (media, format) }.publish(roots, || Ok(()))
}

pub(super) fn install_archive(
    target: (&str, &str),
    package: ArchivePackage,
    begin_install: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    // 下载完成后才拿运行租约；复核安装代次与发布都在同一租约下。
    let _lease = guard::game(target.0)?;
    let roots = Roots::resolve(&workspace(target)?, true)?;
    package.publish(&roots, begin_install)
}

pub(super) fn archive_published(target: (&str, &str), id: &str, job_id: i64) -> io::Result<bool> {
    // 恢复只核对原任务和本地收据，不重新查询站点或读取凭据。
    let Some(workspace) = registered_workspace(target)? else {
        return Ok(false);
    };
    has_archive_receipt(&Roots::resolve(&workspace, false)?, id, job_id)
}

fn has_archive_receipt(roots: &Roots, id: &str, job_id: i64) -> io::Result<bool> {
    // 发布后用户可以移动到另一状态，恢复不能只检查默认禁用目录。
    for (_, root) in roots.ordered() {
        let Some(root) = root else {
            continue;
        };
        let Some(package) = optional(task_cache::local_child(root, id.as_ref()))? else {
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
        for (_, root) in roots.ordered() {
            let Some(root) = root else {
                continue;
            };
            if optional(task_cache::local_child(root, self.receipt.id.as_ref()))?.is_some() {
                return Err(invalid("此 Mod 附件已安装，请先卸载已安装的副本。"));
            }
        }
        let target = roots.required(1)?;
        // 首次安装默认禁用，直到用户确认开启才进入游戏读取的目录。
        self.receipt.publish(target, |stage| archive::extract_mod(self.media, stage), begin_install)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    game: String,
    task: String,
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Operation {
    List,
    Change { ids: Vec<String>, action: Action },
    Import { path: String, enabled: bool },
    ImportArchive { path: String },
}

impl Operation {
    fn apply(self, roots: &Roots) -> io::Result<()> {
        // 调用方已在同一租约下完成工作区选择，动作不再解析用户路径。
        match self {
            Self::List => Ok(()),
            Self::Change { ids, action } => apply(roots, scan(roots)?, (ids, action)),
            Self::Import { path, enabled } => import_folder(roots, Path::new(&path), enabled),
            Self::ImportArchive { path } => import_archive(roots, Path::new(&path)),
        }
    }
}

pub(super) fn run(input: impl Read, out: impl Write) -> io::Result<()> {
    let Request { game, task, operation } = read_request(input)?;
    // 查询只读，写命令持有租约直到序列化同一次扫描的最新状态。
    let writes = !matches!(operation, Operation::List);
    let _lease = writes.then(|| guard::game(&game)).transpose()?;
    let directory = workspace((&game, &task))?;
    let roots = Roots::resolve(&directory, writes)?;
    operation.apply(&roots)?;
    let entries: Vec<_> = scan(&roots)?.into_values().map(|package| package.entry).collect();
    serde_json::to_writer(out, &entries).map_err(io::Error::from)
}

fn read_request<T: DeserializeOwned>(input: impl Read) -> io::Result<T> {
    // 字节上限与 Electron 的对象预算分别约束 stdin 和渲染进程输入。
    let mut bytes = Vec::new();
    input.take(65_537).read_to_end(&mut bytes)?;
    if bytes.len() > 65_536 {
        return Err(invalid("Mod 请求过长。"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::from)
}

fn workspace(target: (&str, &str)) -> io::Result<File> {
    // 页面只传游戏与任务编号；Mod 树从宿主登记重开，与外部正文在线状态无关。
    let data = UserDirs::current()?.data_dir();
    if !importers(&data)?.iter().any(|entry| entry.game_id == target.0) {
        return Err(invalid("游戏没有已登记的 3DMigoto 导入器。"));
    }
    registered_workspace(target)?.ok_or_else(|| invalid("游戏任务已变化，请刷新 Mod 页面。"))
}

fn registered_workspace((game, task): (&str, &str)) -> io::Result<Option<File>> {
    let mut db = database::for_user()?;
    let connection = db.connection().map_err(io::Error::other)?;
    if registry::lookup(connection, game)?.is_some_and(|job| job.job_id.to_string() == task) {
        return optional(task_cache::local_child(&layout::game_root()?, task.as_ref()));
    }
    // 只打开拥有令牌的任务根；即使正文映射已断开，也绝不改从外盘取 Mod 目录。
    let binding = imports::lookup(connection, game)?.filter(|binding| !binding.associated() && binding.job_id.to_string() == task);
    binding.map(|binding| binding.workspace()).transpose()
}

#[cfg(test)]
mod tests;
