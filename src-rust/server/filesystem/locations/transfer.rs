//! 先完成全部目标的跨卷复制，再逐目录发布；
//! 唯一的活动布局提交点是索引的原子替换。
//! 下载服务锁必须覆盖源校验、复制以及索引切换；否则两份数据库可能继续各自写入。
//! 迁移标记只用于识别未提交的目标副本，不能授权删除源目录或占用固定目录。

use super::super::{LAUNCHER_INSTALLERS, descriptor};
use super::archive::{archive, clear_marker, marker, marker_name, move_entries, sync_renamed, workspace};
use super::{INDEX, LEGACY_INDEX, METADATA, Paths, Root, copy, user_dir};
use crate::{
    UiIssue,
    server::{
        config, download,
        metadata::{self, installs},
    },
};
use std::{
    borrow::Cow,
    fs::{self, File},
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
use tempfile::{Builder, TempDir};

// 一对路径描述同一个类别，多个类别可能发布到同一个主目录内。
type Pair<'a> = (&'a Path, &'a Path);

/// 只有实际绝对路径改变的类别才参与复制。
fn moves<'a>(old: &'a Paths, new: &'a Paths) -> impl Iterator<Item = Pair<'a>> {
    [(&old.data, &new.data), (&old.config, &new.config)].into_iter().filter(|(a, b)| a != b).map(|(a, b)| (a.as_path(), b.as_path()))
}

/// 合并位于同一新主目录下的目标，一次重命名即可发布它的多个子目录。
fn targets<'a>(old: &'a Paths, new: &'a Paths) -> impl Iterator<Item = &'a Path> {
    let bundled = old.data != new.data && new.config.starts_with(&new.data);
    moves(old, new).filter_map(move |(_, to)| (!bundled || to != new.config.as_path()).then_some(to))
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

// 旧索引可能带外部编辑的路径；先拒绝相对路径和所有父级跳转。
fn absolute_without_parent(path: &Path) -> bool {
    path.is_absolute() && path.components().all(|part| part != Component::ParentDir)
}

fn overlaps_control_directories(home: &Path, layout: &Paths) -> bool {
    let legacy = home.join(LEGACY_INDEX);
    // 默认主目录可以容纳固定目录；配置目录没有这一例外。
    let overlaps_fixed = |fixed: &Path| {
        (Some(layout.data.as_path()) != layout.logs.parent() && overlap(&layout.data, fixed)) || overlap(&layout.config, fixed)
    };
    overlaps_fixed(&layout.logs.with_file_name(INDEX))
        || overlaps_fixed(&layout.logs.with_file_name(METADATA))
        || overlap(&layout.data, &legacy)
        || overlap(&layout.config, &legacy)
}

fn separate(new: &Paths) -> bool {
    let reserved = [new.data.join("electron"), new.data.join("cache"), new.data.join("Game"), new.data.join(LAUNCHER_INSTALLERS)];
    // 配置不能落进日志目录、下载缓存、启动器安装包目录或游戏的 Prefix。
    let folders = [&new.config, &new.logs];
    !overlap(&new.config, &new.logs) && folders.iter().all(|p| !new.data.starts_with(p) && reserved.iter().all(|root| !overlap(p, root)))
}

pub(super) fn validate_layout(home: &Path, new: &Paths) -> io::Result<()> {
    if !absolute_without_parent(&new.data) || !absolute_without_parent(&new.config) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "存储位置不是规范的绝对路径"));
    }
    if overlaps_control_directories(home, new) {
        return Err(io::Error::other(UiIssue::new("STORAGE_RESERVED_DIRECTORIES", "数据或配置目录不得覆盖固定元数据或布局索引")));
    }
    if !separate(new) {
        return Err(io::Error::other(UiIssue::new(
            "STORAGE_RESERVED_DIRECTORIES",
            "配置、日志、任务缓存、受管游戏和窗口数据必须使用不同目录",
        )));
    }
    Ok(())
}

pub(super) fn validate(home: &Path, old: &Paths, new: &Paths) -> io::Result<()> {
    validate_layout(home, new)?;
    // 未变动的主目录可以容纳新的子目录。其余目标不能吞并原件或位于待复制的源树内。
    let conflict = |to: &Path| {
        overlap(to, &old.config)
            || (overlap(to, &old.logs) && Some(to) != old.logs.parent())
            || old.data.starts_with(to)
            || (old.data != new.data && to.starts_with(&old.data))
    };
    if targets(old, new).any(conflict) {
        return Err(io::Error::other(UiIssue::new("STORAGE_DIRECTORIES_OVERLAP", "新旧数据目录相互嵌套，请选择单独的目标目录")));
    }
    Ok(())
}

fn metadata_conflict(path: &Path) -> io::Error {
    let path = path.display().to_string();
    io::Error::other(UiIssue::new("STORAGE_METADATA_CONFLICT", format!("固定元数据目录存在冲突：{path}")).param("path", path))
}

/// 只接受本程序已经验证的固定库存；同名目录、链接或损坏索引都不能接管。
pub(super) fn check_fixed_metadata(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if !meta.is_dir() => return Err(metadata_conflict(path)),
        result => {
            result?;
        }
    }
    if !metadata::is_managed_fixed(path).map_err(|_| metadata_conflict(path))? {
        return Err(metadata_conflict(path));
    }
    Ok(())
}

/// 用户已选择的空目录可直接替换，恢复默认值时也允许目标尚未创建。
/// 父目录必须真实存在，否则“目标不存在”可能只是外置盘没有挂载。
fn available(path: &Path, id: Option<&str>, fixed_root: bool) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| io::Error::other("目标缺少父目录"))?;
    Root::open_dir(parent)?;
    let directory = match user_dir::open_existing(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    if directory.metadata()?.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::other(UiIssue::new("STORAGE_CHOOSE_OWNED_EMPTY_DIRECTORY", "请选择属于当前用户的空目录")));
    }
    // 恢复默认数据根时，只保留固定目录和属于本次计划的副本。
    if fixed_root {
        check_fixed_metadata(&path.join(METADATA))?;
    }
    if let Some(tag) = id
        && marker(path, tag)?
    {
        return Ok(());
    }
    empty_target(&directory, path, fixed_root)
}

// 检查通过的固定元数据可以留在默认主目录；其他既有目录项不属于本次计划。
fn empty_target(directory: &File, path: &Path, fixed_root: bool) -> io::Result<()> {
    for entry in fs::read_dir(descriptor(directory))? {
        let entry = entry?;
        let name = entry.file_name();
        let preserved = fixed_root && (name == METADATA || ((name == INDEX || name == user_dir::LOGS) && entry.file_type()?.is_dir()));
        if !preserved {
            let path = path.display().to_string();
            return Err(io::Error::other(
                UiIssue::new("STORAGE_DESTINATION_NOT_EMPTY", format!("目标目录非空：{path}")).param("path", path),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_targets(old: &Paths, new: &Paths, id: Option<&str>) -> io::Result<()> {
    targets(old, new).try_for_each(|path| available(path, id, Some(path) == new.logs.parent()))
}

fn require_free_fixed_slot(source: &Path, target: &Path, name: &str) -> io::Result<()> {
    // 外部来源的同名文件、目录或悬空链接均不能占用固定名称。
    match fs::symlink_metadata(source.join(name)) {
        Ok(_) => Err(metadata_conflict(&target.join(name))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// 待办期间目标父目录所在磁盘被卸载或换盘时应保留原件。
pub(super) fn parents(old: &Paths, new: &Paths) -> io::Result<Vec<(PathBuf, u64, u64)>> {
    targets(old, new)
        .map(|path| {
            let parent = path.parent().ok_or_else(|| io::Error::other("目标缺少父目录"))?;
            let meta = Root::open_dir(parent)?.directory.metadata()?;
            Ok((parent.to_owned(), meta.dev(), meta.ino()))
        })
        .collect()
}

/// TempDir 在校验失败后回收本轮暂存，源目录从未就地编辑。
struct Stage<'a> {
    target: &'a Path,
    temp: TempDir,
}

impl<'a> Stage<'a> {
    fn copy_target(target: &'a Path, (old, new): (&'a Paths, &'a Paths), copier: &mut copy::Context<'_>) -> io::Result<Self> {
        let parent = workspace(target, copier.fixed_locations)?;
        // 暂存目录与发布目标同卷且仅当前用户可读。
        let temp = Builder::new().permissions(fs::Permissions::from_mode(0o700)).prefix(".ssmt4-stage-").tempdir_in(parent)?;
        let stage = Self { target, temp };
        stage.copy_subtrees(moves(old, new), copier)?;
        if Some(target) == new.logs.parent() {
            require_free_fixed_slot(stage.temp.path(), target, INDEX)?;
            require_free_fixed_slot(stage.temp.path(), target, METADATA)?;
        }
        Ok(stage)
    }

    /// 一个目标暂存目录承接所有相应的源子树。
    fn copy_subtrees(&self, jobs: impl Iterator<Item = Pair<'a>>, copier: &mut copy::Context<'_>) -> io::Result<()> {
        for (source, to) in jobs {
            let Ok(relative) = to.strip_prefix(self.target) else {
                continue;
            };

            let destination = self.temp.path().join(relative);
            // 逐级拒绝符号链接。其他源子树不能通过一个刚复制的链接重定向目标。
            let mut parent = File::open(self.temp.path())?;
            for name in relative.iter() {
                parent = user_dir::open_child(&parent, Path::new(name))?;
            }
            // 主目录中可能已有一个同名但未使用的旧 config 文件夹，两份数据不能静默合并。
            if fs::read_dir(&destination)?.next().transpose()?.is_some() {
                let path = to.display().to_string();
                return Err(io::Error::other(
                    UiIssue::new("STORAGE_DESTINATION_CONTAINS_OTHER_DATA", format!("目标子目录包含其他来源的数据：{path}"))
                        .param("path", path),
                ));
            }
            // 单独验证每个源根；同名链接不能作为新的复制入口。
            Root::open_dir(source)?;
            copier.tree(source, &destination, true)?;
        }
        Ok(())
    }

    /// 标记与目标内容同批落盘，恢复时可以准确判断是否已完成重命名。
    fn publish(self, id: &str, locations: &Path) -> io::Result<()> {
        let temp = self.temp.path();
        let root = Root::open_dir(temp)?;
        let stamp = marker_name(id);
        if temp.join(&stamp).try_exists()? {
            return Err(io::Error::other("源目录存在同名迁移标记"));
        }
        if Some(self.target) == locations.parent() {
            // 不能替换固定目录的父目录。发布中断时，标记允许下一次重试。
            if marker(self.target, id)? {
                archive(self.target, id, locations)?;
            }
            available(self.target, None, true)?;
            let target = user_dir::ensure_directory(self.target)?;
            Root::open_dir(self.target)?.atomic_write(Path::new(&stamp), id.as_bytes())?;
            // Root 的 O_PATH 句柄可以作锚点，但同步前必须打开同一 inode 的读句柄。
            let source = File::open(descriptor(&root.directory))?;
            return move_entries(&source, &target, &[]);
        }
        root.atomic_write(Path::new(&stamp), id.as_bytes())?;
        // 上次可能已发布此目录但还未来得及切换索引。先保留旧副本，再发布最新源数据。
        if marker(self.target, id)? {
            archive(self.target, id, locations)?;
        }
        let publication = fs::rename(temp, self.target);
        publication.map_err(|error| io::Error::new(error.kind(), format!("发布迁移目标 {}：{error}", self.target.display())))?;
        // 发布成功后暂存路径已经改名，所有权交给目录索引。
        let published = self.temp.keep();
        sync_renamed(&published, self.target)
    }
}

// 各类别可以合并进同一暂存树。未移动的独立配置库仍位于原路径。
fn staged_path<'a>(stages: &[Stage<'_>], path: &'a Path) -> Cow<'a, Path> {
    stages.iter().find_map(|s| path.strip_prefix(s.target).ok().map(|p| Cow::Owned(s.temp.path().join(p)))).unwrap_or(Cow::Borrowed(path))
}

fn preflight(old: &Paths, new: &Paths) -> io::Result<()> {
    let config_dir = user_dir::open_existing(&old.config)?;
    // 先拒绝不支持的库或孤立的 WAL，避免暂存半份无法打开的业务数据。
    config::check_storage_database(&config_dir)?;
    let db = if old.data != new.data {
        crate::server::game_install::task_record::open_at(&old.config.join(config::DATABASE_FILE))?
    } else {
        None
    };
    // 外部下载目标继续使用原来的磁盘身份。只有实际移动的子树才影响恢复。
    let owners = [(&old.config, &new.config), (&old.logs, &new.logs), (&old.data, &new.data)];
    download::check_moving_targets(&old.data.join("cache"), db.as_ref(), |path| {
        owners.iter().find(|(from, _)| path.starts_with(from)).is_some_and(|(from, to)| from != to)
    })?;
    if old.data != new.data || old.config != new.config {
        // 卸载凭据绑定原卷上的目录，不能先复制该登记，再让新卷猜测删除对象。
        crate::server::game_install::registry::check_removal_relocation(&old.config)?;
        crate::server::game_install::check_external_update_relocation(&old.config)?;
    }
    if old.data != new.data {
        // 游戏发布和整树恢复也按旧卷 inode 确认身份，不复制尚未结清的恢复现场。
        crate::server::resource_updater::check_relocation(&old.data)?;
        crate::server::proton::check_relocation(&old.data)?;
    }
    Ok(())
}

/// 在最后一项完成复制和校验前，所有原件和用户选择的目标目录均保持可用。
fn stage_targets<'a>(old: &'a Paths, new: &'a Paths, fixed_locations: &Path) -> io::Result<(Vec<Stage<'a>>, Option<installs::Relocation>)> {
    // 主数据树改变时，已有卸载凭据需要按真实本体身份验证和重绑。
    let changes_data = old.data != new.data;
    let bodies =
        if changes_data { crate::server::game_install::uninstall::Rebind::capture(&old.data, &old.config)? } else { Default::default() };
    let fixed_metadata = old.logs.with_file_name(METADATA);
    let mut copier = copy::Context { paths: old, fixed_metadata: &fixed_metadata, fixed_locations, bodies };
    let stages = targets(old, new).map(|target| Stage::copy_target(target, (old, new), &mut copier)).collect::<io::Result<Vec<_>>>()?;
    let bindings = if changes_data {
        // 已验证的绑定取自暂存树；活动布局提交之前不推进可信代次。
        let staged_data = staged_path(&stages, &new.data);
        let staged_config = staged_path(&stages, &new.config);
        Some(installs::prepare_relocation((&old.data, &old.config), (&staged_data, &staged_config), || {
            copier.bodies.commit_copies(&staged_data, &staged_config)
        })?)
    } else {
        None
    };
    Ok((stages, bindings))
}

pub(super) struct Migration {
    pub lease: File,
    pub bindings: Option<installs::Relocation>,
}

pub(super) fn migrate(home: &Path, layouts: (&Paths, &Paths), plan: &super::Plan) -> io::Result<Migration> {
    let (old, new) = layouts;
    validate(home, old, new)?;
    let current = parents(old, new)?;
    // 旧版计划可能还记录单独日志目的地的父目录；实际发布的父目录仍须全部匹配。
    if !current.iter().all(|parent| plan.parents.contains(parent)) {
        return Err(io::Error::other(UiIssue::new("STORAGE_DESTINATION_CHANGED", "目标磁盘或父目录已更换，请重新选择目录")));
    }
    let id = &plan.id;
    check_targets(old, new, Some(id))?;
    if old.data != new.data && Some(old.data.as_path()) == old.logs.parent() {
        check_fixed_metadata(&old.data.join(METADATA))?;
    }
    // 源数据库检查和复制不能与下载、安装进程的发布交错。
    let lease = download::lock_for_migration(&user_dir::open_existing(&old.data)?)?;
    let locations = new.logs.with_file_name(INDEX);
    if old.data != new.data && Some(new.data.as_path()) == locations.parent() {
        require_free_fixed_slot(&old.data, &new.data, INDEX)?;
    }
    if old.data != new.data || old.config != new.config {
        // 解绑日志保存原卷身份，配置与数据复制之前须先结清可恢复的隔离物。
        crate::server::cache_management::prepare_relocation(id)?;
    }
    preflight(old, new)?;
    let (stages, bindings) = stage_targets(old, new, &locations)?;
    // 先确认所有副本都已写完；之后的每次发布都用本计划标记支持中断重试。
    for stage in stages {
        stage.publish(id, &locations)?;
    }
    Ok(Migration { lease, bindings })
}

/// 本阶段仅整理已停用的目录，失败不撤销成功的数据切换。
pub(super) fn finish(old: &Paths, new: &Paths, id: &str) -> io::Result<()> {
    // 只有活动布局已经提交，目标副本才无需保留迁移中的标记。
    for target in targets(old, new) {
        clear_marker(target, id)?;
    }
    // 仍使用的配置保留其父目录；固定目录保留原位。
    let active = [&new.data, &new.config];
    let locations = new.logs.with_file_name(INDEX);
    for (source, _) in moves(old, new) {
        let fixed_root = Some(source) == locations.parent();
        let still_used = active.iter().any(|p| p.starts_with(source)) || (!fixed_root && new.logs.starts_with(source));
        if still_used || !source.try_exists()? {
            continue;
        }
        archive(source, id, &locations)?;
    }
    Ok(())
}
