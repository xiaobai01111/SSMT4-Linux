//! 删除的唯一入口是已隔离的本体 FD。
//! 容器、日志、完整性索引和正式收据均不进递归清理。

use super::{Installed, VOLUME, conflict, evidence, evidence_error, journal::Intent};
use crate::server::{
    filesystem::{remove_held_dir, storage_volume},
    game_install::{layout, registry},
    metadata, task_cache,
};
use rustix::fs::{AtFlags, RenameFlags, renameat_with, statat};
use std::{collections::BTreeSet, fs::File, io, os::unix::fs::MetadataExt, path::Path, time::UNIX_EPOCH};

pub(super) type Id = [u8; 32];

pub(super) fn device(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().expect("fixed disk identity"))
}

// 基于固定数据根以 NO_XDEV 打开任务、正文、收据和缓存。
pub(crate) struct Volume<'a> {
    path: &'a Path,
    data: &'a File,
    live: u64,
    devices: Option<BTreeSet<u64>>,
}

impl<'a> Volume<'a> {
    pub(super) fn open(path: &'a Path, data: &'a File) -> io::Result<Self> {
        let wrap = evidence_error(VOLUME);
        // 实测设备号相同也不能推翻已登记的卷见证。
        let devices = storage_volume::registered_devices(path, data).map_err(&wrap)?;
        let live = data.metadata().map_err(wrap)?.dev();
        Ok(Self { path, data, live, devices })
    }

    pub(crate) fn accepts(&self, saved: u64) -> io::Result<bool> {
        if saved == self.live || self.devices.as_ref().is_some_and(|devices| devices.contains(&saved)) {
            return Ok(true);
        }
        let fixed = metadata::registered_download_device(self.path, self.data).map_err(evidence_error(VOLUME))?;
        Ok(fixed == Some(saved))
    }

    pub(crate) fn require(&self, saved: u64) -> io::Result<()> {
        if !self.accepts(saved)? {
            return Err(evidence(VOLUME));
        }
        Ok(())
    }

    pub(crate) fn matches_packed(&self, file: &File, saved: [u8; 16]) -> io::Result<bool> {
        let stat = file.metadata()?;
        let (device, inode) = storage_volume::unpack(saved);
        Ok(stat.dev() == self.live && stat.ino() == inode && self.accepts(device)?)
    }

    pub(super) fn rebase(&self, intent: &mut Intent) -> io::Result<()> {
        let saved = device(&intent.parent);
        if device(&intent.receipt) != saved || device(&intent.body) != saved {
            return Err(conflict());
        }
        self.require(saved)?;
        // 只改本次核对的内存副本，不改写已登记的卸载授权。
        for id in [&mut intent.parent, &mut intent.receipt, &mut intent.body] {
            id[..8].copy_from_slice(&self.live.to_le_bytes());
        }
        Ok(())
    }
}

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
