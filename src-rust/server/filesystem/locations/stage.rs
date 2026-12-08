//! 暂存与发布都从已验证的父目录操作，固定根不参与目录交换。
//! 同一目标卷上先构造私有暂存树，身份确认后再发布。

use super::{
    INDEX, METADATA, Paths,
    archive::{Archive, marker, marker_name, move_entries, move_named},
    binding, copy,
    layout::moves,
    target::{Target, child, empty_target, name, require_free_fixed_slot},
    user_dir,
};
use crate::{
    UiIssue,
    server::filesystem::{descriptor, mount_id, remove_held_dir, write_new_at},
};
use rustix::fs::{RenameFlags, renameat_with};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};
use tempfile::{Builder, TempDir};

/// TempDir 在校验失败后回收本轮暂存，源目录从未就地编辑。
pub(super) struct Stage<'a> {
    pub(super) target: &'a Target<'a>,
    workspace: &'a File,
    temp: TempDir,
    pub(super) directory: File,
}

impl<'a> Stage<'a> {
    pub(super) fn copy_target(
        target: &'a Target<'a>,
        (paths, locations): (&Paths, &'a File),
        copier: &mut copy::Context<'_>,
    ) -> io::Result<Self> {
        // 先选同卷工作目录，再重新确认待发布的公开名字没有被换掉。
        let workspace = workspace(target.path, paths, (&target.parent, locations))?;
        target.attached()?;
        let temp =
            Builder::new().permissions(fs::Permissions::from_mode(0o700)).prefix(".ssmt4-stage-").tempdir_in(descriptor(workspace))?;
        let directory = File::open(temp.path())?;
        let stage = Self { target, workspace, temp, directory };
        for (source, to) in moves(copier.paths, paths) {
            if let Ok(relative) = to.strip_prefix(target.path) {
                stage.copy_subtree((source, to), relative, copier)?;
            }
        }
        if target.fixed {
            require_free_fixed_slot(stage.temp.path(), target.path, INDEX)?;
            require_free_fixed_slot(stage.temp.path(), target.path, METADATA)?;
        }
        Ok(stage)
    }

    /// 一个目标暂存目录承接所有相应的源子树，但不能把两个来源合并到同一子目录。
    fn copy_subtree(&self, (source, to): (&Path, &Path), relative: &Path, copier: &mut copy::Context<'_>) -> io::Result<()> {
        let mut parent = self.directory.try_clone()?;
        for name in relative.iter() {
            parent = user_dir::open_child(&parent, Path::new(name))?;
        }
        if fs::read_dir(descriptor(&parent))?.next().transpose()?.is_some() {
            let path = to.display().to_string();
            return Err(io::Error::other(
                UiIssue::new("STORAGE_DESTINATION_CONTAINS_OTHER_DATA", format!("目标子目录包含其他来源的数据：{path}"))
                    .param("path", path),
            ));
        }
        copier.root(source, &parent)
    }

    /// 标记与目标内容同批落盘，恢复时可以准确判断是否已完成重命名。
    pub(super) fn publish(self, id: &str) -> io::Result<()> {
        self.target.attached()?;
        let target = self.target;
        let stamp = marker_name(id);
        if target.fixed {
            return self.publish_fixed(id, &stamp);
        }
        write_new_at(&self.directory, stamp.as_ref(), |file| file.write_all(id.as_bytes()))?;
        self.publish_movable(id)
    }

    fn publish_movable(self, id: &str) -> io::Result<()> {
        // 公开名字在复制完成后仍需保护，按是否有原件选择不同的原子发布方式。
        let target = self.target;
        let (source_name, target_name) = (name(self.temp.path())?, name(target.path)?);
        let Some(original) = &target.original else {
            // 无原件只允许无覆盖发布；已被另一进程占用的目标必须原样保留。
            move_named((self.workspace, source_name), (&target.parent, target_name), (&self.directory, target.path))?;
            drop(self.temp.keep());
            return Ok(());
        };
        let retry = marker(original, id)?;
        if !retry {
            empty_target(original, target.path, false)?;
        }
        // 原目录与新副本原子交换；中断不会让合法待办丢失目标名。
        renameat_with(self.workspace, source_name, &target.parent, target_name, RenameFlags::EXCHANGE)?;
        let Self { workspace, directory, temp, .. } = self;
        // 换出原件之后不能让暂存守卫递归清理该名字。
        let old_path = temp.keep();
        let old_name = name(&old_path)?;
        target.verify_exchange((workspace, &directory), (old_name, target_name), original)?;
        workspace.sync_all()?;
        target.parent.sync_all()?;
        if retry {
            return Archive { path: &old_path, source: original, parent: workspace, workspace, fixed: false }.store(id);
        }
        // 如果另一个写者加了正文，这个目录保留在原卷，不删除任何新文件。
        remove_held_dir(workspace, old_name, original)?;
        workspace.sync_all()
    }

    fn publish_fixed(&self, id: &str, stamp: &str) -> io::Result<()> {
        // 保留固定目录父节点，业务树从同一卷的私有暂存区移入。
        let target = self.target;
        let destination = target.original.as_ref().ok_or_else(|| binding::changed("target", target.path))?;
        if marker(destination, id)? {
            Archive { path: target.path, source: destination, parent: &target.parent, workspace: self.workspace, fixed: true }.store(id)?;
        }
        empty_target(destination, target.path, true)?;
        write_new_at(destination, stamp.as_ref(), |file| file.write_all(id.as_bytes()))?;
        move_entries(&self.directory, destination, &[])
    }
}

impl Target<'_> {
    fn verify_exchange(
        &self,
        (workspace, directory): (&File, &File),
        (old_name, target_name): (&OsStr, &OsStr),
        original: &File,
    ) -> io::Result<()> {
        let old = user_dir::open_existing_child(workspace, Path::new(old_name));
        if old.and_then(|file| binding::same(&file, original)).unwrap_or(false) {
            return Ok(());
        }
        // 只有公开名字仍指向本轮副本时才尝试换回，以免覆盖第三方的目录。
        if child(&self.parent, self.path)?.is_some_and(|file| binding::same(&file, directory).unwrap_or(false)) {
            let _ = renameat_with(workspace, old_name, &self.parent, target_name, RenameFlags::EXCHANGE);
        }
        Err(binding::changed("target", self.path))
    }
}

// 已移动的子树指向本轮暂存对象，未迁移的根则复制旧句柄，不再按名字打开。
pub(super) fn staged(stages: &[Stage<'_>], path: &Path, unchanged: &File) -> io::Result<File> {
    for stage in stages {
        let Ok(relative) = path.strip_prefix(stage.target.path) else { continue };
        return relative
            .iter()
            .try_fold(stage.directory.try_clone()?, |directory, part| user_dir::open_existing_child(&directory, Path::new(part)));
    }
    unchanged.try_clone()
}

// 固定数据根须在控制目录内暂存；同挂载时也可借用其非公开空间，避免无关条目干扰。
pub(super) fn workspace<'a>(target: &Path, paths: &Paths, (parent, locations): (&'a File, &'a File)) -> io::Result<&'a File> {
    if Some(target) == paths.logs.parent()
        || (target.parent() == paths.logs.parent().and_then(Path::parent) && mount_id(parent)? == mount_id(locations)?)
    {
        Ok(locations)
    } else {
        Ok(parent)
    }
}
