//! 待办分别记录目标父目录、原目录和待发布副本的身份；路径和标记不能替代身份。

use super::{
    INDEX, METADATA, Paths, Plan, PlannedParent,
    archive::marker,
    binding::{self, BoundRoot},
    layout::targets,
    user_dir,
};
use crate::{
    UiIssue,
    server::{
        filesystem::{descriptor, mount_id},
        metadata,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

// 冲突诊断给出具体固定目录，便于用户区分它与普通的非空目标。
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

// 检查通过的固定元数据可以留在默认主目录；其他既有目录项不属于本次计划。
pub(super) fn empty_target(directory: &File, path: &Path, fixed_root: bool) -> io::Result<()> {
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

pub(super) fn require_free_fixed_slot(source: &Path, target: &Path, name: &str) -> io::Result<()> {
    // 外部来源的同名文件、目录或悬空链接均不能占用固定名称。
    match fs::symlink_metadata(source.join(name)) {
        Ok(_) => Err(metadata_conflict(&target.join(name))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

// 与旧格式的父目录设备号并行保存，旧版待办仍可在没有新字段时读取。
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlannedTarget {
    path: PathBuf,
    parent: BoundRoot,
    original: Option<BoundRoot>,
    // 只有先持久化暂存树的身份，重启后才有权接管已经改名的副本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    published: Option<BoundRoot>,
}

impl PlannedTarget {
    fn check_child(&self, path: &Path, actual: Option<&File>, id: &str) -> io::Result<()> {
        // 已排队但消失的原件不是首次发布的空位，保留原有离线诊断。
        let Some(actual) = actual else {
            return if self.original.is_some() {
                Err(binding::inaccessible("target", path, io::ErrorKind::NotFound.into()))
            } else {
                Ok(())
            };
        };
        let checked = self
            .original
            .as_ref()
            .ok_or_else(|| binding::changed("target", path))
            .and_then(|expected| expected.check(path, actual, "target"));
        let Err(error) = checked else { return Ok(()) };
        // 只有明确的身份变化才允许尝试解释为上次已发布的副本；离线和权限错误不降级。
        if !UiIssue::from_io(&error).is_some_and(|issue| issue.code == "STORAGE_VOLUME_CHANGED") {
            return Err(error);
        }
        self.published.as_ref().ok_or(error)?.check(path, actual, "target")?;
        if !marker(actual, id)? {
            return Err(binding::changed("target", path));
        }
        Ok(())
    }
}

pub(super) fn parent_path(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| io::Error::other("存储目录缺少父目录"))
}

// 传给目录句柄 API 的必须是末级名称，不使用整条用户路径。
pub(super) fn name(path: &Path) -> io::Result<&OsStr> {
    path.file_name().ok_or_else(|| io::Error::other("存储目录缺少名称"))
}

// 末级打开必须使用已固定的父目录；仅 ENOENT 可以解释为可发布的空位。
pub(super) fn child(parent: &File, path: &Path) -> io::Result<Option<File>> {
    match user_dir::open_existing_child(parent, Path::new(name(path)?)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some).map_err(|error| binding::inaccessible("target", path, error)),
    }
}

pub(super) fn plan_targets(
    (old, new): (&Paths, &Paths),
    selected: &Path,
    previous: Option<(Paths, &Plan)>,
) -> io::Result<(Vec<PlannedParent>, Vec<PlannedTarget>)> {
    let mut parents = Vec::new();
    let mut planned = Vec::new();
    for path in targets(old, new) {
        let parent = parent_path(path)?;
        let fixed = Some(path) == new.logs.parent();
        let mut target = resolve_planned_target((path, parent), fixed, retained_plan(previous.as_ref(), old, (path, selected)))?;
        let original = target.measure_original()?;
        let metadata = target.parent.metadata()?;
        parents.push((parent.to_owned(), metadata.dev(), metadata.ino()));
        planned.push(target.record(parent, original, None)?);
    }
    Ok((parents, planned))
}

// 编辑一个选项不会把另一个已排队目的地上刚换入的盘重新登记。
fn retained_plan<'a>(previous: Option<&'a (Paths, &'a Plan)>, old: &Paths, (path, selected): (&Path, &Path)) -> Option<&'a Plan> {
    previous.filter(|(prior, _)| path != selected && targets(old, prior).any(|other| other == path)).map(|(_, plan)| *plan)
}

fn resolve_planned_target<'a>((path, parent): (&'a Path, &Path), fixed: bool, retained: Option<&Plan>) -> io::Result<Target<'a>> {
    match retained {
        Some(plan) => Target::verify(path, plan, fixed),
        None => Target::selected(path, parent, fixed),
    }
}

/// 同时固定父目录和末级目录；暂存和发布不可重新解析完整路径。
pub(super) struct Target<'a> {
    pub(super) path: &'a Path,
    pub(super) parent: File,
    pub(super) original: Option<File>,
    pub(super) fixed: bool,
}

impl<'a> Target<'a> {
    // 在比较凭据前取得父子句柄，后续核验比较的是这两个对象。
    fn pin(path: &'a Path, parent_path: &Path, fixed: bool) -> io::Result<Self> {
        let parent = binding::open_directory("target-parent", parent_path)?;
        let original = child(&parent, path)?;
        Ok(Self { path, parent, original, fixed })
    }

    fn selected(path: &'a Path, parent: &Path, fixed: bool) -> io::Result<Self> {
        let target = Self::pin(path, parent, fixed)?;
        if let Some(file) = &target.original {
            target.available(file, None)?;
        }
        Ok(target)
    }

    /// 首次选中的目标可以不存在；父目录必须存在，才能区分空路径与外置盘脱离。
    pub(super) fn verify(path: &'a Path, plan: &Plan, fixed: bool) -> io::Result<Self> {
        let parent = parent_path(path)?;
        let target = Self::pin(path, parent, fixed)?;
        target.check_plan(plan, parent)?;
        if let Some(file) = &target.original {
            target.check_available(file, plan)?;
        }
        Ok(target)
    }

    // 先核验父目录，再决定末级目录是否是原件或可信的已发布副本。
    fn check_plan(&self, plan: &Plan, parent: &Path) -> io::Result<()> {
        let Some(saved_targets) = &plan.targets else { return self.check_legacy_parent(plan, parent) };
        let saved = saved_targets
            .iter()
            .find(|entry| entry.path == self.path)
            .ok_or_else(|| binding::unverified("target", self.path, "待办缺少目标身份"))?;
        saved.parent.check(parent, &self.parent, "target-parent")?;
        saved.check_child(self.path, self.original.as_ref(), &plan.id)
    }

    fn check_legacy_parent(&self, plan: &Plan, parent: &Path) -> io::Result<()> {
        // 旧待办只能按原有设备号和 inode 验证父目录，不能重新登记换入的磁盘。
        let metadata = self.parent.metadata()?;
        if !plan.parents.iter().any(|(path, device, inode)| path == parent && (*device, *inode) == (metadata.dev(), metadata.ino())) {
            return Err(binding::changed("target-parent", parent));
        }
        Ok(())
    }

    // 普通目标不能是挂载点本身；固定数据根的业务条目则逐个发布。
    fn check_available(&self, file: &File, plan: &Plan) -> io::Result<()> {
        if !self.fixed && mount_id(file)? != mount_id(&self.parent)? {
            return Err(binding::changed("target", self.path));
        }
        // 旧待办缺少已发布 inode 的凭据，不能仅凭标记接管非空目录。
        self.available(file, plan.targets.as_ref().map(|_| plan.id.as_str()))
    }

    fn available(&self, directory: &File, id: Option<&str>) -> io::Result<()> {
        if directory.metadata()?.uid() != rustix::process::geteuid().as_raw() {
            return Err(io::Error::other(UiIssue::new("STORAGE_CHOOSE_OWNED_EMPTY_DIRECTORY", "请选择属于当前用户的空目录")));
        }
        // 恢复默认数据根时，只保留固定目录和属于本次计划的副本。
        if self.fixed {
            check_fixed_metadata(&self.path.join(METADATA))?;
        }
        if let Some(id) = id
            && marker(directory, id)?
        {
            return Ok(());
        }
        empty_target(directory, self.path, self.fixed)
    }

    fn measure_original(&mut self) -> io::Result<Option<BoundRoot>> {
        let Some(file) = self.original.take() else { return Ok(None) };
        // 普通目录必须与父目录同挂载，否则无法原子交换它们的目录项。
        if !self.fixed && mount_id(&file)? != mount_id(&self.parent)? {
            return Err(binding::unverified("target", self.path, "请选择挂载点内的目录而非挂载点本身"));
        }
        BoundRoot::measure(self.path, &file, "target").map(Some)
    }

    // 固定数据根始终保留原 inode，所以没有可登记的替换 inode。
    pub(super) fn checkpoint(&self, stage: &File) -> io::Result<PlannedTarget> {
        let published = if self.fixed { None } else { Some(BoundRoot::measure(self.path, stage, "target")?) };
        let original = self.original.as_ref().map(|file| BoundRoot::measure(self.path, file, "target")).transpose()?;
        self.record(parent_path(self.path)?, original, published)
    }

    // 父目录身份最后读取，只在前面的末级核验通过后记录。
    fn record(&self, parent: &Path, original: Option<BoundRoot>, published: Option<BoundRoot>) -> io::Result<PlannedTarget> {
        Ok(PlannedTarget {
            path: self.path.to_owned(),
            parent: BoundRoot::measure(parent, &self.parent, "target-parent")?,
            original,
            published,
        })
    }

    /// 不能使用已脱离公开路径的父目录完成交换，也不能覆盖变化后的末级目录。
    pub(super) fn attached(&self) -> io::Result<()> {
        let path = parent_path(self.path)?;
        let parent = binding::open_directory("target-parent", path)?;
        if !binding::same(&parent, &self.parent)? {
            return Err(binding::changed("target-parent", path));
        }
        match (&self.original, child(&self.parent, self.path)?) {
            (None, None) => Ok(()),
            (Some(old), Some(now)) if binding::same(old, &now)? => Ok(()),
            _ => Err(binding::changed("target", self.path)),
        }
    }
}
