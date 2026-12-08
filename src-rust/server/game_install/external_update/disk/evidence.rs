//! 冻结印记保留旧内容和 inode；同一字节数的重写或同名换入都不继承写入授权。

use super::super::invalid;
use crate::{checksum::hex, server::game_install::verification::matches_hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, digest::Output};
use std::{
    fs::File,
    io,
    os::unix::fs::{FileExt, MetadataExt},
};

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
// 日志只保存会用于批准移动的旧件摘要，不保存玩家文件内容。
#[serde(deny_unknown_fields)]
pub(crate) struct Preimage {
    pub(in crate::server::game_install::external_update) stamp: Stamp,
    sha256: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
// mtime 可被手动改回，ctime 与 inode 一起证明预览后尚未重写。
#[serde(deny_unknown_fields)]
pub(in crate::server::game_install::external_update) struct Stamp {
    node: (u64, u64),
    pub size: u64,
    pub mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    pub fn capture(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        // 硬链接或其他用户可写的文件不受此目录的发布约束，不能成为预像。
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
            return Err(invalid("外部文件不是独立的私有普通文件"));
        }
        Ok(Self {
            node: (meta.dev(), meta.ino()),
            size: meta.len(),
            mode: meta.mode(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    // 散列与读取结束后的 fstat 绑定到同一份快照。
    pub fn check(self, file: &File) -> io::Result<()> {
        if Self::capture(file)? != self {
            return Err(invalid("读取期间文件已改变"));
        }
        Ok(())
    }

    // 比较移入对象时保留设备、inode、大小、模式及 mtime，不接受同名复制。
    pub fn moved_to(self, moved: Self) -> bool {
        self == (Self { changed: self.changed, ..moved })
    }
}

impl Preimage {
    pub fn from_digest(stamp: Stamp, sha256: Output<Sha256>) -> Self {
        Self { stamp, sha256: hex(sha256) }
    }

    // Linux 改名会刷新 ctime；移入隔离槽后须再用其余印记及内容区分竞争替换。
    pub fn matches_moved(&self, file: &File, stamp: Stamp) -> io::Result<bool> {
        if !self.stamp.moved_to(stamp) {
            return Ok(false);
        }
        let matches = matches_hex(&digest_at::<Sha256>(file, stamp.size, &mut |_| {})?, &self.sha256);
        stamp.check(file)?;
        Ok(matches)
    }
}

// 固定偏移和读取上限；截短是错误，不把已读前缀当作完整文件。
pub(super) fn digest_at<D: Digest>(file: &File, size: u64, report: &mut dyn FnMut(u64)) -> io::Result<Output<D>> {
    digest_until::<D>(file, size, (&|| false, report))
}

// 大成员按块查取消；与系统调用被信号打断区分，后者仍重试同一偏移。
pub(super) fn digest_until<D: Digest>(
    file: &File,
    size: u64,
    (stop, report): (&dyn Fn() -> bool, &mut dyn FnMut(u64)),
) -> io::Result<Output<D>> {
    let mut digest = D::new();
    let mut buffer = [0; 64 * 1024];
    let mut offset = 0;
    while offset < size {
        if stop() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = (size - offset).min(buffer.len() as u64) as usize;
        let read = match file.read_at(&mut buffer[..count], offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        // 短读按内核实际返回的字节推进，后续读取从该偏移继续。
        digest.update(&buffer[..read]);
        offset += read as u64;
        report(offset);
    }
    Ok(digest.finalize())
}
