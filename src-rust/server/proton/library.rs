//! 只给本应用发布的目录签发卸载标识；Steam 和手动放入的版本也可独立发现。
//! 登记描述当前安装，不等于某个历史任务成功；
//! 读操作不能给下载中的临时目录补签收据。

use super::{catalog::valid_id, kind::Kind, layout, legacy, registry, workspace::Legacy};
use crate::server::filesystem::{UserDirs, open_existing, user_home};
use rustix::fs::{Mode, OFlags, openat};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// 收据中的原始字段参与所有权校验；旧显示名的兜底只写入登记，不改写文件。
#[derive(Deserialize, PartialEq, Serialize)]
pub(super) struct Receipt {
    pub id: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub family: String,
    // 新安装随包冻结这两个字段；查看历史包时缺失不代表默认架构或默认来源。
    pub family_id: Option<String>,
    pub arch: Option<String>,
    // 旧收据仍可授权卸载，但不是新任务已经成功发布的证明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_job: Option<i64>,
    // 新收据同时绑定实际的家族与版本目录；不从可能已改名的上游来源反推它们。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<Published>,
}

#[derive(Deserialize, PartialEq, Serialize)]
pub(super) struct Published<S = String> {
    pub family_dir: S,
    pub version_dir: S,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
// 真实路径用于合并别名。可卸载属性只授予主数据目录内的受管安装。
struct Local {
    id: String,
    version: String,
    path: PathBuf,
    source: &'static str,
    managed: bool,
    can_remove: bool,
    imported: bool,
    // 受管条目的 missing 描述目录或收据不可用，不是对运行时完整性的再次验包。
    missing: bool,
    family: String,
    family_id: Option<String>,
    arch: Option<String>,
    package_type: String,
}

/// 旧根先于新类别锁释放：清理旧空目录期间，同类别的新宿主不能进入。
pub(super) struct Library {
    pub legacy: Option<Legacy>,
    pub published_root: File,
    pub published_path: PathBuf,
    pub kind: Kind,
    pub(super) _layout: File,
}

impl Library {
    /// 改名后、写完成记录前退出时，用该次任务的收据补齐目录同步。
    pub(super) fn published(&self, id: &str, job: i64) -> io::Result<bool> {
        super::jobs::publication::reconcile(self, id, job)
    }
}

/// 扫描只检查入口文件的执行位，绝不运行发现的脚本。
pub(super) fn runnable(kind: Kind, path: &Path) -> bool {
    kind.executable().is_some_and(|entry| fs::metadata(path.join(entry)).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

// 纯展示只取正文；签发卸载权限的调用方还须拿到解码时打开的同一个文件。
pub(super) fn read_receipt(kind: Kind, directory: &File) -> io::Result<Receipt> {
    read_receipt_with_file(kind, directory).map(|(receipt, _)| receipt)
}

pub(super) fn read_receipt_with_file(kind: Kind, directory: &File) -> io::Result<(Receipt, File)> {
    // 用持有的版本目录打开本类收据。NONBLOCK 防止被替换的管道阻塞本地查询。
    let flags = OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(openat(directory, kind.marker(), flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "安装收据不是普通文件"));
    }
    let mut text = String::new();
    const LIMIT: u64 = 64 * 1024;
    (&file).take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "组件收据超出读取限额"));
    }
    let receipt: Receipt = toml::from_str(&text).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if !valid_id(&receipt.id) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "收据内的版本标识无效"));
    }
    Ok((receipt, file))
}

pub(super) use super::removal::uninstall;

fn scan(kind: Kind, (folder, source): (&Path, &'static str), entries: &mut BTreeMap<PathBuf, Local>) -> io::Result<()> {
    let contents = match fs::read_dir(folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    for item in contents {
        let Some(version) = inspect(kind, item?, source)? else {
            continue;
        };
        // 扫描顺序决定外部来源的名称；不能通过链接为外部目录授予删除权。
        entries.entry(version.path.clone()).or_insert(version);
    }
    Ok(())
}

fn inspect(kind: Kind, item: fs::DirEntry, source: &'static str) -> io::Result<Option<Local>> {
    let id = item.file_name().to_string_lossy().into_owned();
    // 暂存和卸载目录可能包含完整的工具树，在发布前不应出现在本地列表。
    if id.starts_with('.') {
        return Ok(None);
    }
    let path = item.path();
    // 小写库里的旧收据只交给升级器；争锁时不能把待迁移目录当成可选运行时。
    if source == "SSMT4" && fs::symlink_metadata(path.join(kind.marker())).is_ok() {
        return Ok(None);
    }
    if !runnable(kind, &path) {
        return Ok(None);
    }
    Ok(Some(Local {
        managed: false,
        can_remove: false,
        imported: false,
        missing: false,
        family: String::new(),
        family_id: None,
        arch: None,
        package_type: "unknown".into(),
        version: id.clone(),
        id,
        path: path.canonicalize()?,
        source,
    }))
}

// 外部库或旧工作根离线时，仍需展示已经提交的受管快照。旧根诊断由迁移预检返回。
fn scan_optional(kind: Kind, location: (&Path, &'static str), entries: &mut BTreeMap<PathBuf, Local>) -> io::Result<()> {
    use io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};
    match scan(kind, location, entries) {
        Err(e) if matches!(e.kind(), PermissionDenied | NotADirectory | NotFound) => Ok(()),
        result => result,
    }
}

fn discovered(kind: Kind, directory: &Path) -> io::Result<BTreeMap<PathBuf, Local>> {
    let mut entries = BTreeMap::new();
    // 优先采用 Steam 发现的外部版本名称，用户目录中的别名不能把它标为 SSMT4。
    for (folder, source) in super::discovery::folders(&user_home()?) {
        scan_optional(kind, (&folder, source), &mut entries)?;
    }
    if fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_dir()) {
        scan_optional(kind, (directory, "SSMT4"), &mut entries)?;
    }
    Ok(entries)
}

pub(super) fn import(kind: Kind, selected: &Path) -> io::Result<serde_json::Value> {
    // 命令行同样核对声明中的工具入口，选择器返回的路径必须为绝对路径。
    let entry = kind.executable().ok_or_else(|| io::Error::other(format!("{} 未声明可导入的运行入口", kind.label())))?;
    if !selected.is_absolute() {
        return Err(io::Error::other(format!("请选择包含可执行 {entry} 文件的绝对目录")));
    }
    let library = Library::lock(kind)?;
    let path = selected.canonicalize()?;
    if !runnable(kind, &path) {
        return Err(io::Error::other(format!("请选择包含可执行 {entry} 文件的安装目录")));
    }
    // 第一次导入刚好选中了旧树时，先记住它的收据；升级后应定位到新的受管路径。
    let old = selected_legacy(&library, &path);
    let warnings = legacy::replay(&library)?;
    if let Some(id) = old {
        return migrated_import(&library, &id, warnings);
    }
    record_external(&library, path)
}

fn migrated_import(library: &Library, id: &str, warnings: Vec<String>) -> io::Result<serde_json::Value> {
    let row = registry::get_by_id(library.kind, id)?
        .filter(|row| row.state == "installed")
        .ok_or_else(|| io::Error::other(format!("迁移所选版本失败：{}", warnings.join("；"))))?;
    if let Some(old) = &library.legacy
        && old.path.join(id).try_exists()?
    {
        return Err(io::Error::other("旧目录仍然存在，无法确认所选版本已经迁移"));
    }
    let target = library.published_path.join(row.family_dir).join(row.version_dir);
    Ok(serde_json::json!({ "path": target, "added": false }))
}

fn record_external(library: &Library, path: PathBuf) -> io::Result<serde_json::Value> {
    let dirs = UserDirs::current()?;
    let rows = registry::rows(library.kind)?;
    // 不允许通过显式导入把冲突中或尚未提交的同一发布路径变成可选择的外部版本。
    if rows.iter().any(|r| r.state != "installed" && library.published_path.join(&r.family_dir).join(&r.version_dir) == path) {
        return Err(io::Error::other("所选版本仍有未结清的安装操作"));
    }
    let entries = versions(&dirs, library.kind, rows)?;
    let added = !entries.contains_key(&path) && super::imports::record(&path)?;
    Ok(serde_json::json!({ "path": path, "added": added }))
}

// 只承认小写根的直接子目录，不能根据收据把外部导入路径“提升”为受管版本。
fn selected_legacy(library: &Library, path: &Path) -> Option<String> {
    let old = library.legacy.as_ref()?;
    if path.parent()? != old.path {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let directory = layout::open_dir(&old.directory, name).ok()?;
    let receipt = read_receipt(library.kind, &directory).ok()?;
    (receipt.id == name).then_some(receipt.id)
}

fn imported(kind: Kind, path: PathBuf) -> Local {
    let id = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    // 外接盘暂时断开时仍列出记录，以便用户查看原路径或移除登记。
    Local {
        version: id.clone(),
        id,
        missing: !runnable(kind, &path),
        path,
        source: "手动导入",
        managed: false,
        can_remove: false,
        imported: true,
        family: String::new(),
        family_id: None,
        arch: None,
        package_type: "unknown".into(),
    }
}

/// 查询仅在发现旧收据或未决意图时尝试非阻塞恢复，争锁时读取已提交的快照。
pub(super) fn local(kind: Kind) -> io::Result<serde_json::Value> {
    let dirs = UserDirs::current()?;
    let directory = dirs.data_dir().join(kind.installed_directory());
    let (rows, warnings) = legacy::refresh(kind, &dirs)?;
    // 只用本类别登记覆盖远程操作。外部同名工具不占附件，离线登记仍占有原标识。
    // 挂起变更尚不能算已安装，也不能容许相同附件重新入队。
    let actions: BTreeMap<_, _> = rows
        .iter()
        .map(|row| {
            let action = if row.state == "installed" { "installed" } else { "blocked" };
            (row.id.clone(), action)
        })
        .collect();
    let entries = versions(&dirs, kind, rows)?;
    let mut versions: Vec<_> = entries.into_values().collect();
    versions.sort_by(|a, b| b.managed.cmp(&a.managed).then(a.version.cmp(&b.version)).then(a.id.cmp(&b.id)));
    Ok(serde_json::json!({ "directory": directory, "versions": versions, "warnings": warnings, "releaseActions": actions }))
}

/// 安装器取本地版本的原始路径字节，不从界面显示路径或可编辑名称反推运行时。
pub(crate) fn installer_runtimes(kind: Kind) -> io::Result<Vec<(PathBuf, String)>> {
    let dirs = UserDirs::current()?;
    let (rows, _) = legacy::refresh(kind, &dirs)?;
    let entries = versions(&dirs, kind, rows)?;
    Ok(entries.into_values().filter(|item| !item.missing && runnable(kind, &item.path)).map(|item| (item.path, item.version)).collect())
}

// 外部记录先按真实路径合并。图形库没有可执行 Proton 入口，也不读取导入表。
fn external(dirs: &UserDirs, kind: Kind) -> io::Result<BTreeMap<PathBuf, Local>> {
    if !kind.external_discovery() {
        return Ok(BTreeMap::new());
    }
    let mut entries = discovered(kind, &dirs.data_dir().join(kind.id()))?;
    for path in super::imports::paths()? {
        // 后来被自动发现时保留原来源，忘记导入仍只删路径登记。
        entries.entry(path.clone()).or_insert_with(|| imported(kind, path)).imported = true;
    }
    Ok(entries)
}

fn versions(dirs: &UserDirs, kind: Kind, rows: Vec<registry::Row>) -> io::Result<BTreeMap<PathBuf, Local>> {
    let mut entries = external(dirs, kind)?;
    let work = dirs.data_dir().join(kind.id());
    let path = dirs.data_dir().join(kind.installed_directory());
    // 活动库可能暂时离线；此时仍列登记，在每条记录上禁用卸载，不删账本。
    let root = open_existing(&path).ok();
    for row in rows {
        let target = path.join(&row.family_dir).join(&row.version_dir);
        if row.state != "installed" {
            // Steam 快捷方式也可能指向未提交的目录，不能将半成品混入已安装列表。
            entries.remove_entry(&target);
            if row.state == "migrating" {
                entries.remove_entry(&work.join(row.id));
            }
            continue;
        }
        // 登记优先于 Steam 别名；缺失的树仍保留受管身份，但不向界面授予删除权。
        let record = local_managed(kind, (target, root.as_ref()), row);
        merge_managed(&mut entries, record);
    }
    Ok(entries)
}

// 同一路径先前可能已独立导入；升级后的卸载和忘记登记仍是两种操作。
fn merge_managed(entries: &mut BTreeMap<PathBuf, Local>, mut record: Local) {
    let slot = entries.entry(record.path.clone());
    if let std::collections::btree_map::Entry::Occupied(existing) = &slot {
        record.imported = existing.get().imported;
    }
    slot.insert_entry(record);
}

fn local_managed(kind: Kind, (path, root): (PathBuf, Option<&File>), row: registry::Row) -> Local {
    let receipt = root
        .and_then(|dir| layout::open_dir(dir, &row.family_dir).ok())
        .and_then(|dir| layout::open_dir(&dir, &row.version_dir).ok())
        .and_then(|dir| read_receipt(kind, &dir).ok());
    // 所有权和入口完整性是两件事；入口损坏但收据完整的包仍可卸载。
    let missing = !receipt.is_some_and(|saved| row.matches(&saved));
    Local {
        path,
        id: row.id,
        version: row.version,
        family: row.family_name,
        family_id: row.family_id,
        arch: row.arch,
        package_type: row.package_type,
        source: "SSMT4",
        managed: true,
        can_remove: !missing,
        imported: false,
        missing,
    }
}
