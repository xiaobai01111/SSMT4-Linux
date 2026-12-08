//! 分配器独占创建十进制任务目录。
//! 正文、传输和业务日志可共存，不能按“非空”判断冲突。

use super::{Job, acquisition::Package};
use crate::server::{
    download::TaskId,
    filesystem::storage_volume,
    proton::{
        install::{Private, Work},
        layout,
        library::Library,
    },
    task_cache,
};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

/// 恢复时路径与父目录身份缺一不可；
/// 完成的传输还能证明已发布归档的 inode。
pub(super) struct Binding {
    pub(super) id: TaskId,
    pub(super) path: PathBuf,
    pub(super) parent: [u8; 16],
    pub(super) archive: Option<[u8; 16]>,
}

impl Binding {
    fn check(&self, path: &Path, dir: &File) -> io::Result<()> {
        // 原始路径字节也必须匹配；不把路径规范化后相等视为同一次目标预留。
        if self.path.as_os_str() != path.as_os_str() || !storage_volume::matches_packed(dir, self.parent)? {
            return Err(io::Error::other("下载任务的归档路径或父目录已被替换"));
        }
        Ok(())
    }
}

impl Job {
    fn private(&self) -> io::Result<Private> {
        let root = task_cache::root()?;
        let (path, directory) = task_cache::open_task(&root, self.id)?;
        let name = self.id.to_string();
        if self.work_name.as_ref().is_some_and(|saved| saved != &name) {
            return Err(io::Error::other("工作目录与安装任务标识不符"));
        }
        let private = Private { directory, path, kind: self.kind };
        private.attached()?;
        if let Some(bound) = &self.binding {
            bound.check(&private.path.join("archive"), &private.directory)?;
        }
        Ok(private)
    }

    /// 已改名后不需要再次读取大归档，但必须补齐原解包父目录的同步。
    pub(super) fn sync_prior(&self) -> io::Result<()> {
        self.private()?.sync_prior()
    }

    /// 终态重放只移除身份一致的正文与解包凭据；日志自身留给任务管理器结算。
    pub(super) fn clean_published(&self) -> io::Result<()> {
        let private = self.private()?;
        private.clean_published(self.binding.as_ref().and_then(|bound| bound.archive))
    }

    pub(super) fn workspace<'a>(&self, library: &'a Library) -> io::Result<Work<'a>> {
        let private = self.private()?;
        layout::distinct(&private.directory, &library.published_root)?;
        let target = private.path.join("archive");
        Ok(Work { target, private, library, job_id: self.id })
    }

    /// 宿主恢复时不能重建空缓存来代替已经绑定的下载，否则可能重新请求同一附件。
    pub(super) fn saved_work<'a>(&self, package: &Package<'a>) -> io::Result<Work<'a>> {
        if self.work_name.is_none() || self.binding.is_none() {
            return Err(io::Error::other("下载任务缺少已绑定的传输或目录"));
        }
        self.workspace(package.library)
    }
}
