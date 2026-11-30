//! 只有初始化生产者实际写入并发布的候选才取得原始身份。

use crate::server::{
    filesystem::{FileMark, write_at},
    resource_updater::{
        cache, invalid,
        manifest::{self, FULL_LIMIT},
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{File, Metadata},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
// 设备号参与比较，防止另一块磁盘上的同号 inode 被视为本次发布对象。
pub(super) struct Identity(pub u64, pub u64);

impl From<&Metadata> for Identity {
    fn from(meta: &Metadata) -> Self {
        Self(meta.dev(), meta.ino())
    }
}

// ctime 区分重复使用的 inode，并防止修改后还原相同字节的文件被误领。
#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Seal {
    pub(super) file: Identity,
    changed: (i64, i64),
    pub(super) hash: [u8; 32],
}

impl Seal {
    pub(super) fn approves_restore(&self, original: &FileMark, returned: &Self) -> bool {
        // 只有原印记和产物摘要共同相符才允许更新 ctime。等字节替代物不能继承凭据。
        let (device, inode, _) = original.identity;
        self.file == Identity(device, inode) && self.file == returned.file && self.changed == original.changed && self.hash == returned.hash
    }
}

pub(super) fn stamp(meta: &Metadata) -> (Identity, (i64, i64)) {
    (meta.into(), (meta.ctime(), meta.ctime_nsec()))
}

pub(super) type ContentStamp = (Identity, (i64, i64));

pub(super) fn body(file: &File, limit: u64) -> io::Result<(Vec<u8>, ContentStamp)> {
    // 保留读取前的身份，再检查读取期间正文没有变化或增长。
    let before = stamp(&file.metadata()?);
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit || before != stamp(&file.metadata()?) {
        return Err(invalid("资源初始化记录已变化或超过大小限制"));
    }
    Ok((bytes, before))
}

pub(in crate::server::resource_updater) struct Candidate {
    pub file: File,
    pub bytes: Vec<u8>,
    // 正常恢复与后续盘点共用此身份，直到最后一次核对仍保留原文件句柄。
    pub(super) seal: Seal,
}

impl Candidate {
    pub(in crate::server::resource_updater) fn inspect(directory: &File, name: &str) -> io::Result<Option<Self>> {
        // 与旧恢复共用记录所有者、链接数和大小检查。
        let Some(file) = cache::open_record(directory, name, FULL_LIMIT as u64)? else {
            return Ok(None);
        };
        let (bytes, (original, changed)) = body(&file, FULL_LIMIT as u64)?;
        manifest::check_size(&bytes)?;
        let seal = Seal { file: original, changed, hash: Sha256::digest(&bytes).into() };
        Ok(Some(Self { file, bytes, seal }))
    }

    pub(in crate::server::resource_updater) fn persist(dir: &File, name: &str, bytes: &[u8]) -> io::Result<Self> {
        let mut writer = None;
        // 先保存创建时的描述符。发布后的同名文件只有属于这个 inode，才能取得来源凭据。
        write_at(dir, OsStr::new(name), |file| {
            file.write_all(bytes)?;
            writer = Some(file.try_clone()?);
            Ok(())
        })?;
        let original = writer.ok_or_else(|| invalid("未固定资源初始化候选"))?;
        let candidate = Self::required(dir, name)?;
        if candidate.seal.file != Identity::from(&original.metadata()?) || candidate.bytes != bytes {
            return Err(invalid(format!("资源初始化候选 {name} 已被替换")));
        }
        Ok(candidate)
    }

    pub(in crate::server::resource_updater) fn required(dir: &File, name: &str) -> io::Result<Self> {
        // 正常恢复必须凑齐两份；只读盘点则允许先前已经回收一份。
        Self::inspect(dir, name)?.ok_or_else(|| invalid(format!("缺少已登记的资源初始化候选 {name}")))
    }

    pub(in crate::server::resource_updater) fn unlink(&self, dir: &File, name: &str) -> io::Result<bool> {
        // 旧版恢复也只删除本次亲自读取并核验过的对象。
        // 有新硬链接或候选换名时，ctime 会使本次凭据失效。
        if stamp(&self.file.metadata()?) != (self.seal.file, self.seal.changed) {
            return Ok(false);
        }
        cache::remove_opened(dir, name, &self.file)
    }
}

// 位置顺序固定为索引和本地版本账本，回执不接收相对路径或外部路径。
pub(in crate::server::resource_updater) type Pending = [Candidate; 2];
