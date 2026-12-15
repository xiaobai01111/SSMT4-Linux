//! 只在已验证归档的任务内解包。
//! 跨重启凭据绑定实际目录，而不是通配清除 unpack-*。

#[cfg(test)]
mod tests;

use super::{install::Private, layout};
use crate::server::{
    download::object_identity,
    filesystem::{clear_directory, descriptor, storage_volume},
    task_cache,
};
use rustix::fs::{AtFlags, Mode, mkdirat, unlinkat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

pub(super) const JOURNAL: &str = "stage.json";
const PREFIX: &str = "unpack-";

/// 目录名仅用于寻址；任务目录、类别父目录和解包树都要匹配记录的设备号和 inode。
#[derive(Serialize, Deserialize)]
pub(super) struct Proof {
    task: [u8; 16],
    kind: super::kind::Kind,
    container: [u8; 16],
    // 允许借用已存在的类别目录；
    // 只有亲自创建的空目录可以在任务结束时移除。
    owned_container: bool,
    name: String,
    tree: [u8; 16],
    // 下载账本可能已经结算。保留解包时固定的归档身份，供终态重放独立核对。
    pub(super) archive: [u8; 16],
}

fn conflict() -> io::Error {
    io::Error::other("解包暂存的路径或对象身份与本任务不符")
}

fn matches_directory(file: &File, identity: [u8; 16]) -> io::Result<bool> {
    // 解包目录沿用组件布局的大端身份，不能按下载归档的字节序读取。
    let identity = u128::from_be_bytes(identity);
    storage_volume::matches(file, ((identity >> 64) as u64, identity as u64))
}

// 仅缺失表示清理已完成；链接、跨挂载或权限错误都需要保留凭据。
fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn prior(private: &Private) -> io::Result<Option<Proof>> {
    inspect(private).map(|entry| entry.map(|(_, proof)| proof))
}

// 读和计量从同一个固定句柄进行，且沿用解包回收使用的目录身份。
pub(super) fn inspect(private: &Private) -> io::Result<Option<(File, Proof)>> {
    let Some(file) = task_cache::open_record(&private.directory, OsStr::new(JOURNAL))? else {
        return Ok(None);
    };
    let proof: Proof = serde_json::from_reader(BufReader::new(&file))?;
    let token = proof.name.strip_prefix(PREFIX).ok_or_else(conflict)?;
    // 不能拿另一任务或另一类别的日志授权删除，更不从磁盘接收带路径分隔符的暂存名。
    if !matches_directory(&private.directory, proof.task)?
        || proof.kind != private.kind
        || token.len() != 16
        || !token.bytes().all(|ch| ch.is_ascii_alphanumeric())
    {
        return Err(conflict());
    }
    Ok(Some((file, proof)))
}

impl Proof {
    fn directory(&self, parent: &File, name: &str, identity: [u8; 16]) -> io::Result<Option<File>> {
        let directory = optional(layout::local_dir(parent, name))?;
        if let Some(held) = &directory
            && !matches_directory(held, identity)?
        {
            return Err(conflict());
        }
        Ok(directory)
    }

    fn container(&self, private: &Private) -> io::Result<Option<File>> {
        self.directory(&private.directory, self.kind.installed_directory(), self.container)
    }

    fn tree(&self, parent: &File) -> io::Result<Option<File>> {
        self.directory(parent, &self.name, self.tree)
    }

    pub(super) fn cache_tree(&self, private: &Private) -> io::Result<Option<(PathBuf, File)>> {
        let Some(parent) = self.container(private)? else {
            return Ok(None);
        };
        // 平铺包发布后树随原 inode 移走，不能按它的身份去正式安装库追踪。
        let path = private.path.join(self.kind.installed_directory()).join(&self.name);
        Ok(self.tree(&parent)?.map(|tree| (path, tree)))
    }

    fn retire(&self, private: &Private, partial: bool) -> io::Result<()> {
        if let Some(parent) = self.container(private)? {
            if let Some(tree) = self.tree(&parent)? {
                // 强杀后的不完整解包必须从零开始。
                // 已发布的包装层只允许 rmdir，不删额外文件。
                if partial {
                    clear_directory(&tree)?;
                }
                self.tree(&parent)?.ok_or_else(conflict)?;
                unlinkat(&parent, self.name.as_str(), AtFlags::REMOVEDIR)?;
            }
            parent.sync_all()?;
            if self.owned_container {
                self.prune_container(private)?;
            }
        }
        // 先同步父目录再解除日志；反序会让一次中断留下不再能安全识别的残树。
        unlinkat(&private.directory, JOURNAL, AtFlags::empty())?;
        private.directory.sync_all()
    }

    fn prune_container(&self, private: &Private) -> io::Result<()> {
        self.container(private)?.ok_or_else(conflict)?;
        // 例如用户在本类别内另存了诊断文件，不得为了移除任务目录而递归清理。
        match unlinkat(&private.directory, self.kind.installed_directory(), AtFlags::REMOVEDIR) {
            Ok(()) | Err(Errno::NOTEMPTY | Errno::EXIST) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn finish(&self, private: &Private) -> io::Result<()> {
        self.retire(private, false)
    }
}

pub(super) fn sync_prior(private: &Private) -> io::Result<()> {
    let Some(proof) = prior(private)? else {
        return Ok(());
    };
    if let Some(parent) = proof.container(private)? {
        // 平铺包改名后只剩类别父目录；
        // 有包装的包还要同步其原始源父。
        if let Some(tree) = proof.tree(&parent)? {
            tree.sync_all()?;
        }
        parent.sync_all()?;
    }
    Ok(())
}

/// 在整个解包与发布周期持有两个 FD：发布平铺包用 parent，剥离包装层用 directory。
pub(super) struct Stage<'a> {
    pub(super) parent: File,
    pub(super) directory: File,
    pub(super) name: String,
    private: &'a Private,
}

impl<'a> Stage<'a> {
    pub(super) fn begin(private: &'a Private, archive: &File) -> io::Result<Self> {
        if let Some(old) = prior(private)? {
            old.retire(private, true)?;
        }
        let kind = private.kind;
        let made = match mkdirat(&private.directory, kind.installed_directory(), Mode::RWXU) {
            Ok(()) => true,
            Err(Errno::EXIST) => false,
            Err(error) => return Err(error.into()),
        };
        let parent = layout::local_dir(&private.directory, kind.installed_directory())?;
        let path = tempfile::Builder::new().prefix(PREFIX).rand_bytes(16).tempdir_in(descriptor(&parent))?.keep();
        let name = basename(&path)?.to_owned();
        let directory = layout::local_dir(&parent, &name)?;
        let proof = Proof {
            task: layout::identity(&private.directory)?,
            kind,
            container: layout::identity(&parent)?,
            owned_container: made,
            tree: layout::identity(&directory)?,
            name,
            archive: object_identity(archive)?,
        };
        // 名字和身份均持久化后才向 bsdtar 交出句柄，提前退出最多留下尚未使用的空目录。
        parent.sync_all()?;
        task_cache::save(&private.directory, OsStr::new(JOURNAL), &proof)?;
        Ok(Self { parent, directory, name: proof.name, private })
    }

    /// 句柄不会被改名重定向，但若活动名称被换绑，不能向错误的库提交结果。
    pub(super) fn attached(&self) -> io::Result<()> {
        self.private.attached()?;
        let parent = layout::local_dir(&self.private.directory, self.private.kind.installed_directory())?;
        let tree = layout::local_dir(&parent, &self.name)?;
        if layout::identity(&parent)? != layout::identity(&self.parent)? || layout::identity(&tree)? != layout::identity(&self.directory)? {
            return Err(conflict());
        }
        Ok(())
    }
}

fn basename(path: &Path) -> io::Result<&str> {
    path.file_name().and_then(OsStr::to_str).ok_or_else(conflict)
}
