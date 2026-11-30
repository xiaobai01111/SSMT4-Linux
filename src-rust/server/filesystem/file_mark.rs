//! 清理日志保存原扫描指定的文件印记。改名可能改变 ctime，其余属性仍须逐一相符。

use rustix::fs::{AtFlags, StatxFlags, statx};
use serde::{Deserialize, Serialize};
use std::{fs::File, io, os::unix::fs::MetadataExt, time::SystemTime};

// 依序保存 Linux 设备、inode、挂载号。目录锚不含会随业务改变的元数据。
pub(crate) type FileIdentity = (u64, u64, u64);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileMark {
    pub identity: FileIdentity,
    pub changed: (i64, i64),
    pub allocated: u64,
    pub links: u64,
    pub directory: bool,
    // 与恢复判断一起持久保存大小、权限和 mtime，避免只用 inode 接纳换入正文。
    length: u64,
    mode: u32,
    owner: (u32, u32),
    modified: (i64, i64),
}

impl FileMark {
    pub(crate) fn measured(file: &File) -> io::Result<(Self, SystemTime)> {
        // 同一个元数据结构同时给容量快照和持久日志，避免两次 fstat 泄漏不一致的时间。
        let m = file.metadata()?;
        let allocated = m.blocks().checked_mul(512).ok_or_else(|| io::Error::other("文件分配空间溢出"))?;
        let mark = Self {
            identity: (m.dev(), m.ino(), mount_id(file)?),
            allocated,
            links: m.nlink(),
            directory: m.is_dir(),
            length: m.len(),
            mode: m.mode(),
            owner: (m.uid(), m.gid()),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        };
        Ok((mark, m.modified()?))
    }

    pub(crate) fn capture(file: &File) -> io::Result<Self> {
        Self::measured(file).map(|(mark, _)| mark)
    }

    pub(crate) fn ordinary_leaf(&self) -> bool {
        // 空目录只走 rmdir。普通文件须只有一个链接，设备、管道与链接本身均不授权。
        self.directory || (self.mode & libc::S_IFMT == libc::S_IFREG && self.links == 1)
    }

    pub(crate) fn after_rename(&self, found: &Self) -> bool {
        // 发生改名之前必须核对完整印记；只有在该操作之后才允许 ctime 变化。
        let mut moved = found.clone();
        moved.changed = self.changed;
        *self == moved
    }
}

pub(crate) fn mount_id(file: &File) -> io::Result<u64> {
    // 同设备可以由多个挂载访问，持久日志不能授权其他挂载的同 inode。
    let info = statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
    if info.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "文件系统未返回挂载身份"));
    }
    Ok(info.stx_mnt_id)
}
