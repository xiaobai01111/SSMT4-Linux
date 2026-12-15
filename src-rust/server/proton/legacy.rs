//! 旧版以小写根下的目录名保存附件 ID；升级只搬可信的整树，不改写历史收据。
//! 文件系统搬移和 SQLite 意图不可能同时提交，因此每次重放都重新核实名称和短期对象身份。

use super::{
    archive, catalog,
    kind::Kind,
    layout,
    library::{Library, Receipt, read_receipt},
    registry::{self, Row},
    removal,
};
use crate::server::filesystem::{UserDirs, descriptor, open_existing};
use rustix::fs::{RenameFlags, renameat_with};
use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

/// 纯读命令不等候下载器持有的类别锁；只有磁盘或登记中确有线索才尝试恢复。
pub(super) fn refresh(kind: Kind, dirs: &UserDirs) -> io::Result<(Vec<Row>, Vec<String>)> {
    let rows = registry::rows(kind)?;
    match needs_replay(kind, dirs, &rows) {
        Ok(true) => refresh_pending(kind, rows),
        Ok(false) => Ok((rows, Vec::new())),
        Err(error) => Ok((rows, vec![error.to_string()])),
    }
}

fn needs_replay(kind: Kind, dirs: &UserDirs, rows: &[Row]) -> io::Result<bool> {
    // 已有待办时不要求旧根仍然存在；比如改名后只剩发布根，仍能继续提交。
    if rows.iter().any(|row| row.state != "installed") {
        return Ok(true);
    }
    // 业务库重建时没有意图可作线索，真实大写根仍须核对其已签发的版本收据。
    match open_existing(&dirs.data_dir().join(kind.installed_directory())) {
        Ok(_) => return Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    old_root_needs_lock(kind, &dirs.data_dir().join(kind.id()))
}

fn refresh_pending(kind: Kind, rows: Vec<Row>) -> io::Result<(Vec<Row>, Vec<String>)> {
    // 争锁不是失去版本，也不是迁移警告，直接沿用进门时的已提交快照。
    let library = match Library::lock(kind) {
        Ok(library) => library,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok((rows, Vec::new())),
        Err(error) => return Ok((rows, vec![error.to_string()])),
    };
    // 即使尾部扫描失败，之前的单项事务也已提交；释放类别锁前重新取得快照。
    let warnings = replay(&library).unwrap_or_else(|error| vec![error.to_string()]);
    let current = registry::rows(kind)?;
    Ok((current, warnings))
}

fn old_root_needs_lock(kind: Kind, path: &Path) -> io::Result<bool> {
    let directory = match open_existing(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    let mut empty = true;
    for entry in fs::read_dir(descriptor(&directory))? {
        empty = false;
        // 预检遇到权限错误也交给逐项恢复，不能因一个不可读的旧目录遗漏其他版本。
        if !matches!(entry.and_then(|item| candidate(kind, item)), Ok(None)) {
            return Ok(true);
        }
    }
    // 空的旧根也需要拿锁才能安全移除；只有手工内容时无需打扰它。
    Ok(empty)
}

fn candidate(kind: Kind, entry: fs::DirEntry) -> io::Result<Option<String>> {
    // 无法无损表达为 UTF-8 的名称不是协议允许的附件 ID，不能从有损文本重建路径。
    let Ok(id) = entry.file_name().into_string() else {
        return Ok(None);
    };
    // 文件类型来自目录项自身，不跟随指向 Steam 或隐藏工作区的目录链接。
    if !entry.file_type()?.is_dir() {
        return Ok(None);
    }
    if !catalog::valid_id(&id) {
        return Ok(None);
    }
    match fs::symlink_metadata(entry.path().join(kind.marker())) {
        Ok(metadata) => Ok(metadata.is_file().then_some(id)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// 调用者持续持有类别锁。单项冲突作为诊断保留；别的家族仍可独立完成升级。
pub(super) fn replay(library: &Library) -> io::Result<Vec<String>> {
    let mut warnings = Vec::new();
    let rows = replay_rows(library, &mut warnings)?;
    super::adoption::recover(library, &rows, &mut warnings)?;
    let Some(legacy) = &library.legacy else {
        return Ok(warnings);
    };
    let known = rows.into_iter().map(|row| row.id).collect();
    for item in fs::read_dir(descriptor(&legacy.directory))? {
        let result = item.and_then(|entry| scan_entry(library, entry, &known));
        if let Err(error) = result {
            warnings.push(error.to_string());
        }
    }
    Ok(warnings)
}

fn replay_rows(library: &Library, warnings: &mut Vec<String>) -> io::Result<Vec<Row>> {
    // 先还原意图占据的固定位置，再扫描新候选；不能为同一旧树重新挑选空闲目录。
    let rows = registry::rows(library.kind)?;
    for row in &rows {
        if let Err(error) = resume(library, row) {
            warnings.push(format!("{}：{error}", row.id));
        }
    }
    Ok(rows)
}

fn scan_entry(library: &Library, entry: fs::DirEntry, known: &HashSet<String>) -> io::Result<()> {
    match candidate(library.kind, entry)? {
        None => Ok(()),
        Some(id) => scan_one(library, &id, known).map_err(|e| io::Error::new(e.kind(), format!("{id}：{e}"))),
    }
}

fn resume(library: &Library, row: &Row) -> io::Result<()> {
    match row.state.as_str() {
        "migrating" => reconcile(library, row),
        "removing" => removal::recover(library, row),
        "publishing" => replay_publish(library, row),
        "installed" => Ok(()),
        _ => Err(io::Error::other("未知的安装登记状态")),
    }
}

fn replay_publish(library: &Library, row: &Row) -> io::Result<()> {
    let job = row.install_job.ok_or_else(|| io::Error::other("发布登记缺少任务标识"))?;
    // 尚无目标不是失败，只有 worker 能从冻结归档继续。复用发布者同一事务，不写第二次完成。
    library.published(&row.id, job).map(|_| ())
}

fn scan_one(library: &Library, id: &str, known: &HashSet<String>) -> io::Result<()> {
    let Some((_, source)) = old_source(library, id)? else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "扫描后旧安装目录已消失"));
    };
    let saved = read_receipt(library.kind, &source)?;
    // 旧叶名和收据必须互证。复制到另一个名字下的同类收据也不能触发搬移。
    if saved.id != id {
        return Ok(());
    }
    if known.contains(id) {
        return Err(io::Error::other("旧目录仍在，附件已有安装登记；保留两侧内容"));
    }
    // 预留前冻结真实来源身份；同名源被替换后不能靠标签相同继续移动。
    let package = package_type(library.kind, &saved, &source);
    let identity = layout::identity(&source)?;
    let row = registry::reserve(library, &saved, (package, Some(identity)))?;
    reconcile(library, &row)
}

// NotFound 才是未占用；链接、权限不足或不是目录绝不能按缺失处理。
fn existing(parent: &File, name: &str) -> io::Result<Option<File>> {
    match layout::open_dir(parent, name) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 缺少旧根只代表来源不存在，不能退回新工作区去解释同名目录。
fn old_source<'a>(library: &'a Library, id: &str) -> io::Result<Option<(&'a File, File)>> {
    let Some(legacy) = &library.legacy else {
        return Ok(None);
    };
    Ok(existing(&legacy.directory, id)?.map(|source| (&legacy.directory, source)))
}

fn owned(kind: Kind, row: &Row, directory: &File) -> io::Result<()> {
    if Some(layout::identity(directory)?) != row.object_id {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "迁移目录已被另一对象替换"));
    }
    if !row.matches(&read_receipt(kind, directory)?) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "旧安装收据不再匹配迁移登记"));
    }
    Ok(())
}

/// worker 也可单独重放自己的 V11 发布。仅所有权冲突终止请求；同步和事务错误必须可重试。
pub(super) fn reconcile(library: &Library, row: &Row) -> io::Result<()> {
    library.roots_attached()?;
    reconcile_paths(library, row).map_err(path_conflict)?.sync_all()?;
    if let Some(legacy) = &library.legacy {
        legacy.directory.sync_all()?;
    }
    library.roots_attached()?;
    // 旧收据的数字不是当前缓存的所有权凭据；只提交安装登记，不接管下载现场。
    registry::complete(library.kind, row)
}

// 所有名字都相对于已固定的目录 FD，此处的 ENOENT 说明收据或刚验证的名称消失。
// 同步源/目的和提交事务在调用方完成，不能把这些错误误报为安装冲突。
fn path_conflict(error: io::Error) -> io::Error {
    let missing = matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory);
    if missing || error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
        return io::Error::new(io::ErrorKind::InvalidData, error);
    }
    error
}

fn reconcile_paths(library: &Library, row: &Row) -> io::Result<File> {
    let family = layout::ensure(&library.published_root, &row.family_dir)?;
    let source = old_source(library, &row.id)?;
    let target = existing(&family, &row.version_dir)?;
    match (source, target) {
        (Some((parent, source)), None) => {
            owned(library.kind, row, &source)?;
            // 同卷整树移动；EXDEV 和目标竞争直接报错，绝不复制或清理原件。
            renameat_with(parent, row.id.as_str(), &family, row.version_dir.as_str(), RenameFlags::NOREPLACE)?;
        }
        (None, Some(_)) => (),
        (Some(_), Some(_)) => {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "迁移源和目标同时存在"));
        }
        (None, None) => {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "迁移源和目标均不存在"));
        }
    }
    // 即使是改名后的重放，也须重新打开固定最终路径，确认对象身份后再提交事务。
    let current = layout::open_dir(&library.published_root, &row.family_dir)?;
    let installed = layout::open_dir(&current, &row.version_dir)?;
    owned(library.kind, row, &installed)?;
    if old_source(library, &row.id)?.is_some() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "迁移后的旧名称已被占用"));
    }
    Ok(current)
}

// 对历史包只信离线来源线索；目录名字看起来像 WineHQ 不构成来源证明。
fn known_source(kind: Kind, saved: &Receipt) -> bool {
    if let Some(id) = &saved.family_id {
        return catalog::is_source(kind, id);
    }
    catalog::family_id(kind, &saved.id).is_some_and(|id| catalog::is_source(kind, &id))
}

// 判型不影响旧包的归属：来源已消失、入口损坏时仍保留登记供用户卸载。
pub(super) fn package_type(kind: Kind, saved: &Receipt, directory: &File) -> &'static str {
    if known_source(kind, saved) {
        return "source";
    }
    disk_package(kind, directory)
}

/// 磁盘资格检查不相信显示名和历史来源；用于没有旧表可交叉验证的收据恢复。
pub(super) fn disk_package(kind: Kind, directory: &File) -> &'static str {
    let root = descriptor(directory).join(".");
    if archive::payload_root(kind, &root).is_ok() {
        return "binary";
    }
    // V11 图形包可能有一层包装与并列的应用收据；只在判型时忽略收据，不整理树。
    let wrapper = wrapper(kind, &root);
    if wrapper.as_ref().is_some_and(|path| archive::payload_root(kind, path).is_ok()) {
        return "binary";
    }
    if headers(kind, &root) || wrapper.as_deref().is_some_and(|path| headers(kind, path)) {
        return "source";
    }
    "unknown"
}

fn wrapper(kind: Kind, root: &Path) -> Option<PathBuf> {
    let mut result = None;
    // 同一级有第二项就不能认为第一项是唯一包装；隐藏运行时目录也算一项。
    for item in fs::read_dir(root).ok()? {
        let item = item.ok()?;
        if item.file_name() == kind.marker() {
            continue;
        }
        if result.is_some() || !item.file_type().ok()?.is_dir() {
            return None;
        }
        result = Some(item.path());
    }
    result
}

fn headers(kind: Kind, root: &Path) -> bool {
    use super::kind::Archive;
    let Archive::WindowsLibraries { legacy_headers, .. } = kind.archive() else { return false };
    legacy_headers.iter().any(|path| has_header(root, path))
}

fn has_header(root: &Path, path: &[String]) -> bool {
    let Some((file, parents)) = path.split_last() else { return false };
    let mut entry = root.to_owned();
    for segment in parents {
        // 每一层都必须是实际目录，不能跟随用户链接到包外。
        entry.push(segment);
        if !fs::symlink_metadata(&entry).is_ok_and(|meta| meta.is_dir()) {
            return false;
        }
    }
    fs::symlink_metadata(entry.join(file)).is_ok_and(|meta| meta.is_file())
}
