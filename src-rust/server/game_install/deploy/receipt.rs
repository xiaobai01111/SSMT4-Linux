//! 收据不在可能被第三方向导写入的目录中暂存；
//! 先记录本次生成的文件身份，再独占发布。

use super::{
    Deployment, conflict,
    disk::{self, Id},
    journal::Journal,
    product,
};
use crate::server::{
    download::object_identity,
    filesystem::{descriptor, storage_volume},
    game_install::{layout::RECEIPT, registry::Receipt},
};
use rustix::fs::{RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

const STAGE: &str = ".game-receipt-";

#[derive(Serialize, Deserialize)]
pub(super) struct Proof {
    pub(super) initial: String,
    file: Id,
}

fn selected<'a>(d: &Deployment<'a>, j: &Journal) -> io::Result<Cow<'a, str>> {
    match j.prefix_product(d.plan)? {
        Some((path, _)) => Ok(Cow::Owned(product::prefix_name(path))),
        None => Ok(Cow::Borrowed(&d.plan.entry)),
    }
}

// 磁盘与库层使用同一持久化的入口选择，恢复不重新搜索产物位置。
fn body(d: &Deployment<'_>, entry: &str) -> io::Result<Vec<u8>> {
    Ok(serde_json::to_vec(&Receipt { entry, ..Receipt::from_plan(d.id, d.plan, d.sha) })?)
}

impl Proof {
    pub(super) fn stage<T>(task: &File, write: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<(Self, T)> {
        let mut tmp = tempfile::Builder::new().prefix(STAGE).rand_bytes(16).tempfile_in(descriptor(task))?;
        let value = write(tmp.as_file_mut())?;
        tmp.as_file().sync_all()?;
        // 将暂存名与正文同时持久化，重启后有据可查，而非按名称猜测谁留下了文件。
        let (file, path) = tmp.keep().map_err(|e| e.error)?;
        let initial = path.file_name().and_then(OsStr::to_str).ok_or_else(|| conflict("收据暂存名"))?.to_owned();
        task.sync_all()?;
        Ok((Self { initial, file: object_identity(&file)? }, value))
    }

    pub(super) fn install(&self, task: &File, root: &File, name: &str) -> io::Result<()> {
        disk::staged_name(STAGE, &self.initial)?;
        match disk::regular(task, self.initial.as_ref()) {
            Ok(f) if storage_volume::matches_packed(&f, self.file)? => {
                renameat_with(task, self.initial.as_str(), root, name, RenameFlags::NOREPLACE)?;
            }
            // 源文件消失只允许重放已发布身份；
            // 下面不能用同文不同 inode 的收据代替。
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(_) => return Err(conflict(name)),
        }
        root.sync_all()?;
        task.sync_all()
    }

    fn check(&self, root: &File, bytes: &[u8]) -> io::Result<()> {
        let mut file = self.bound_file(root, RECEIPT)?;
        // 先限制长度，不能按磁盘回报的任意文件大小分配内存。
        if file.metadata()?.len() != bytes.len() as u64 {
            return Err(conflict(RECEIPT));
        }
        let mut actual = vec![0; bytes.len()];
        file.read_exact(&mut actual)?;
        if actual != bytes {
            return Err(conflict(RECEIPT));
        }
        Ok(())
    }

    // 原暂存文件可用于持久化校验基线，也可在成功后由回收器认领。
    // 读取时仍需固定 inode，不能把恰好同名的玩家文件移入正式根。
    pub(super) fn staged_file(&self, task: &File) -> io::Result<File> {
        disk::staged_name(STAGE, &self.initial)?;
        let file = crate::server::task_cache::open_record(task, self.initial.as_ref())?.ok_or(io::ErrorKind::NotFound)?;
        self.check_identity(file, &self.initial)
    }

    pub(super) fn bound_file(&self, root: &File, name: &str) -> io::Result<File> {
        self.check_identity(disk::regular(root, Path::new(name))?, name)
    }

    // 暂存和正式位置各自安全打开，之后共用同一份原始文件身份。
    fn check_identity(&self, file: File, name: &str) -> io::Result<File> {
        if !storage_volume::matches_packed(&file, self.file)? {
            return Err(conflict(name));
        }
        Ok(file)
    }
}

pub(super) fn install(d: &Deployment<'_>, root: &File, j: &mut Journal) -> io::Result<()> {
    let bytes = body(d, &selected(d, j)?)?;
    // 忽略或替换旧收据会掩盖目录冲突；
    // 只有同一个已保存的暂存证明可继续。
    if j.receipt.is_none() {
        j.receipt = Some(Proof::stage(&d.task, |file| file.write_all(&bytes))?.0);
        j.save(d)?;
    }
    let proof = j.receipt.as_ref().ok_or_else(|| conflict(RECEIPT))?;
    proof.install(&d.task, root, RECEIPT)?;
    proof.check(root, &bytes)
}

pub(super) fn check<'a>(d: &Deployment<'a>, root: &File, j: &Journal) -> io::Result<Cow<'a, str>> {
    // 重启时既核对归属又核对回执字段，不能从数字目录名重建登记。
    let receipt = j.receipt.as_ref().ok_or_else(|| conflict(RECEIPT))?;
    let entry = selected(d, j)?;
    receipt.check(root, &body(d, &entry)?)?;
    Ok(entry)
}
