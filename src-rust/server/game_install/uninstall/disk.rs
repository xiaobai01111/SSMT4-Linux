//! 删除的唯一入口是已隔离的本体 FD。
//! 容器、日志、完整性索引和正式收据均不进递归清理。

use super::{Installed, conflict, journal::Intent};
use crate::server::{
    filesystem::remove_held_dir,
    game_install::{layout, registry},
    task_cache,
};
use rustix::fs::{AtFlags, RenameFlags, renameat_with, statat};
use std::{fs::File, io, os::unix::fs::MetadataExt, path::Path, time::UNIX_EPOCH};

pub(super) type Id = [u8; 32];

// 目录清空时 ctime 会正常变化。
// 出生时间不变，可区分重启前已被回收再分配的 inode。
pub(super) fn identity(file: &File) -> io::Result<Id> {
    let m = file.metadata()?;
    let birth = m.created().map_err(|e| io::Error::new(e.kind(), format!("此卷无法提供安全卸载所需的创建时间：{e}")))?;
    let stamp = birth.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    let fields = [m.dev(), m.ino(), stamp.as_secs(), u64::from(stamp.subsec_nanos())];
    let mut id = [0; 32];
    for (slot, n) in id.as_chunks_mut::<8>().0.iter_mut().zip(fields) {
        *slot = n.to_le_bytes();
    }
    Ok(id)
}

// ENOENT 才表示空名；
// 链接、挂载、非目录和权限错误都不可解释为上次已经删完。
fn child(parent: &File, name: &str) -> io::Result<Option<File>> {
    match task_cache::local_child(parent, name.as_ref()) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn vacant(parent: &File, name: &str) -> io::Result<()> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => Err(conflict()),
    }
}

pub(super) struct Site<'a> {
    pub data: File,
    job: String,
    pub root: File,
    pub row: &'a Installed,
}

impl<'a> Site<'a> {
    // 每次从已固定的数据根逐级打开，不允许编号目录成为挂载别名。
    fn current(data: &File, job: &str) -> io::Result<File> {
        let games = task_cache::local_child(data, "Game".as_ref())?;
        task_cache::local_child(&games, job.as_ref())
    }

    pub fn locate(data: &Path, row: &'a Installed) -> io::Result<Self> {
        Self::locate_in(task_cache::open_business_path(data)?, row)
    }

    pub(super) fn locate_in(data: File, row: &'a Installed) -> io::Result<Self> {
        layout::check_folder(&row.folder)?;
        if row.job_id <= 0 {
            return Err(conflict());
        }
        let job = row.job_id.to_string();
        let root = Self::current(&data, &job)?;
        Ok(Self { data, job, root, row })
    }

    pub fn receipt(&self) -> io::Result<File> {
        // 不依赖入口健全，但不能把目录离线、容器不在或收据不符当作可以解除登记。
        task_cache::local_child(&self.root, layout::PREFIX.as_ref())?;
        registry::verified_receipt(&self.root, self.row)
    }

    // 固定 FD 防止路径重定向，重开则证明原 FD 仍位于这次授权的公开位置。
    pub fn attached(&self, i: &Intent) -> io::Result<()> {
        let current = Self::current(&self.data, &self.job)?;
        if identity(&current)? != i.parent || identity(&self.root)? != i.parent || identity(&self.receipt()?)? != i.receipt {
            return Err(conflict());
        }
        Ok(())
    }

    pub fn source(&self) -> io::Result<File> {
        task_cache::local_child(&self.root, self.row.folder.as_ref())
    }

    pub fn isolate(&self, i: &Intent, hidden: &str) -> io::Result<()> {
        self.attached(i)?;
        if let Some(source) = child(&self.root, &self.row.folder)? {
            if identity(&source)? != i.body {
                return Err(conflict());
            }
            // 不覆盖既有隐藏名；改名后复核实际移走的对象，不能凭 rename 返回值开始递归。
            renameat_with(&self.root, self.row.folder.as_str(), &self.root, hidden, RenameFlags::NOREPLACE)?;
        }
        self.moved(i, hidden)?.ok_or_else(conflict)?;
        self.root.sync_all()
    }

    // 原名必须保持空闲；出现替代目录时保留双方，不能凭相同游戏名完成本次清理。
    pub fn moved(&self, i: &Intent, hidden: &str) -> io::Result<Option<File>> {
        self.attached(i)?;
        vacant(&self.root, &self.row.folder)?;
        let file = child(&self.root, hidden)?;
        if let Some(f) = &file
            && identity(f)? != i.body
        {
            return Err(conflict());
        }
        Ok(file)
    }

    pub fn release(&self, i: &Intent, hidden: &str) -> io::Result<()> {
        // empty 阶段只做 rmdir；
        // 即使原目录被补写，也绝不会重入清空操作。
        if let Some(f) = self.moved(i, hidden)? {
            remove_held_dir(&self.root, hidden, &f)?;
        }
        self.root.sync_all()?;
        self.attached(i)?;
        vacant(&self.root, &self.row.folder)?;
        vacant(&self.root, hidden)
    }
}
