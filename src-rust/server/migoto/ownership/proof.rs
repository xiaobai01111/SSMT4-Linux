//! 私有证明的密封属性与正文同一次发布；修改普通 JSON 或复制回执不能取得清理权限。

use super::tree::{Identity, Inventory, conflict, identity};
use crate::server::{
    filesystem::{FileMark, write_new_at},
    task_cache::open_record,
};
use rustix::fs::{XattrFlags, fgetxattr, fsetxattr};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
};

pub(super) const NAME: &str = "proof";
// 密封和正文共用文件句柄，绝不使用另一个可独立替换的摘要路径。
const SEAL: &str = "user.ssmt4.migoto-issued-v1";
// 即使文件在读取期间增长，也只多读取一个字节来识别超限。
const LIMIT: usize = 16 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proof {
    context: (Identity, Identity, String),
    pub(super) root: Identity,
    pub(super) entries: Inventory,
}

pub(super) fn load((parent, name): (&File, &str), anchor: &File) -> io::Result<(Proof, FileMark)> {
    // 按私有父目录打开固定叶名，排除链接和其他非普通文件。
    let mut file = open_record(anchor, NAME.as_ref())?.ok_or_else(conflict)?;
    let mark = FileMark::capture(&file)?;
    let meta = file.metadata()?;
    if meta.len() > LIMIT as u64 || meta.mode() & 0o077 != 0 {
        return Err(conflict());
    }
    let mut seal = [0; 32];
    if fgetxattr(&file, SEAL, &mut seal[..])? != seal.len() {
        return Err(conflict());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    (&mut file).take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    // 同一次读取必须同时匹配签发摘要和打开时的文件代次。
    if bytes.len() > LIMIT || Sha256::digest(&bytes)[..] != seal || FileMark::capture(&file)? != mark {
        return Err(conflict());
    }
    let proof: Proof = serde_json::from_slice(&bytes)?;
    // 移动或复制证明到其他任务、父目录或模式不会继承权限。
    if proof.context != (identity(parent)?, identity(anchor)?, name.into()) {
        return Err(conflict());
    }
    Ok((proof, mark))
}

pub(super) fn save((parent, name): (&File, &str), anchor: &File, (root, entries): (Identity, Inventory)) -> io::Result<()> {
    let proof = Proof { context: (identity(parent)?, identity(anchor)?, name.into()), root, entries };
    let bytes = serde_json::to_vec(&proof)?;
    if bytes.len() > LIMIT {
        return Err(conflict());
    }
    // 先写并密封未命名的证明。扩展属性不受支持时不发布无法安全撤销的部署。
    write_new_at(anchor, NAME.as_ref(), |file| {
        file.write_all(&bytes)?;
        fsetxattr(file, SEAL, Sha256::digest(&bytes).as_ref(), XattrFlags::CREATE)?;
        Ok(())
    })
}
