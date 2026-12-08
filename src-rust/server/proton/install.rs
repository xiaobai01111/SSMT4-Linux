//! 下载器只负责归档；worker 持有库锁，先核验同一个文件句柄，再交给解包器。

use super::{
    archive,
    catalog::Release,
    kind::Kind,
    layout,
    library::Library,
    stage::{self, Stage},
};
use crate::server::{
    download::{DownloadManager, DownloadSpec, TaskId, transfer_binding},
    filesystem::{descriptor, open_existing, storage_volume},
};
use rustix::fs::{AtFlags, Mode, OFlags, openat, unlinkat};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

/// 下载器打开绝对目标，安装器始终按已固定的任务目录打开同一归档。
pub(super) struct Work<'a> {
    pub(super) target: PathBuf,
    pub(super) private: Private,
    pub(super) library: &'a Library,
    pub(super) job_id: i64,
}

/// 工作区不拥有顶层任务目录。归档、阶段凭据以外的条目归各自日志所有者处理。
pub(super) struct Private {
    pub(super) directory: File,
    pub(super) path: PathBuf,
    pub(super) kind: Kind,
}

impl Private {
    // 固定 FD 保护目录内的访问；再核对活动路径，避免目录已脱离用户正在使用的缓存。
    pub(super) fn attached(&self) -> io::Result<()> {
        if layout::identity(&open_existing(&self.path)?)? != layout::identity(&self.directory)? {
            return Err(io::Error::other("活动任务缓存目录已被替换"));
        }
        Ok(())
    }

    /// 改名后先同步原解包父，再同步数字任务目录，两处均不依赖归档仍然存在。
    pub(super) fn sync_prior(&self) -> io::Result<()> {
        self.attached()?;
        stage::sync_prior(self)?;
        self.directory.sync_all()
    }

    pub(super) fn clean_published(&self, archive: Option<[u8; 16]>) -> io::Result<()> {
        self.attached()?;
        // 清除正文之后才释放凭据，掉电重放仍能识别已经验证的那个 inode。
        let proof = stage::prior(self)?;
        if let Some(id) = archive.or_else(|| proof.as_ref().map(|p| p.archive)) {
            remove_archive(&self.directory, id)?;
        }
        if let Some(proof) = proof {
            proof.finish(self)?;
        }
        self.directory.sync_all()
    }
}

impl Work<'_> {
    fn archive_file(directory: &File) -> io::Result<File> {
        // 先用 O_PATH 固定 inode，排除链接、设备和管道后才打开读权限。
        let leaf = pinned_archive(directory)?;
        if !leaf.metadata()?.is_file() {
            return Err(io::Error::other("缓存的安装包不是普通文件"));
        }
        let readable = File::open(descriptor(&leaf));
        readable.map_err(|e| io::Error::new(e.kind(), format!("无法读取缓存的安装包：{e}")))
    }

    fn completed(&self, file: &File) -> io::Result<()> {
        let root = self.private.path.parent().ok_or_else(|| io::Error::other("工作目录缺少缓存根"))?;
        // 提交时的快照尚没有最终 inode；在下载器交接完成后读取原子凭据，避免冒认同内容替代品。
        let Some((target, parent, Some(id))) = transfer_binding(root, self.job_id)? else {
            return Err(io::Error::other("归档缺少完成传输的发布凭据"));
        };
        if self.target.as_os_str() != target.as_os_str()
            || !storage_volume::matches_packed(&self.private.directory, parent)?
            || !storage_volume::matches_packed(file, id)?
        {
            return Err(io::Error::other("已完成的任务归档或父目录被替换"));
        }
        Ok(())
    }

    /// 重启、缓存复用或 SHA-512 均定位读取完整归档，不改变 bsdtar 随后读取的偏移。
    pub(super) fn verified(
        &self,
        release: &Release,
        (fresh, report): (Option<(&DownloadManager, TaskId)>, crate::server::game_install::progress::Report<'_>),
    ) -> io::Result<File> {
        let file = Self::archive_file(&self.private.directory)
            .map_err(|e| io::Error::new(e.kind(), format!("无法打开该任务已下载的安装包：{e}")))?;
        self.completed(&file)?;
        // 只有本进程刚发布、同一 inode 的 SHA-256 凭据可以省去再次读取正文。
        if let (Some((manager, id)), Some(digest)) = (fresh, release.checksum.sha256())
            && file.metadata()?.len() == release.info.size
            && manager.verified_file(id, &file, &digest).map_err(io::Error::other)?
        {
            return Ok(file);
        }
        release
            .checksum
            .matches(&file, release.info.size, report)?
            .then_some(file)
            .ok_or_else(|| io::Error::other("安装包的长度或校验摘要不匹配"))
    }

    pub(super) fn extract(&self, archive: File, processed: &mut dyn FnMut(u64, Option<u64>)) -> io::Result<Stage<'_>> {
        self.library.roots_attached()?;
        self.private.attached()?;
        let stage = Stage::begin(&self.private, &archive)?;
        // 子进程必须继承已固定的工作目录，而不是再次解析可能被替换的临时名称。
        archive::unpack(archive, &descriptor(&stage.directory), processed)?;
        Ok(stage)
    }
}

// 校验与清理共用无副作用的路径句柄；
// 权限、类型和内容检查由各自调用方决定。
fn pinned_archive(directory: &File) -> io::Result<File> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(File::from(openat(directory, "archive", flags, Mode::empty())?))
}

fn remove_archive(directory: &File, saved: [u8; 16]) -> io::Result<()> {
    // 改名后归档可能被手工归还或覆盖。只清除本次校验或原传输能够证明的那个 inode。
    let file = match pinned_archive(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    if !storage_volume::matches_packed(&file, saved)? {
        return Err(io::Error::other("归档已被其他条目替换"));
    }
    Ok(unlinkat(directory, "archive", AtFlags::empty())?)
}

impl Release {
    pub(super) fn download_spec(&self, path: &Path) -> DownloadSpec {
        // 任务冻结的长度和摘要在首次下载与重启校验中必须一致。
        let mut spec = DownloadSpec::new(&self.url, path);
        spec.expected_length = Some(self.info.size);
        spec.sha256 = self.checksum.sha256();
        spec
    }
}
