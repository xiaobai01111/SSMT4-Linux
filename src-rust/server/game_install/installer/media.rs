//! 安装器、Prefix 和最终目录都由已打开的目录约束；显示路径不能作为后续的写入凭据。

use super::{bad, hex, pe};
use crate::server::{
    download::hash_span,
    filesystem::{descriptor, storage_volume},
    game_install::{
        layout,
        manifest::{self, Hash, Install, Plan},
    },
    task_cache,
};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

type Identity = (u64, u64);

pub(super) fn identity(file: &File) -> io::Result<Identity> {
    // inode 只在设备内唯一；存储迁移前后不能仅凭 inode 数字认同。
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}

// 四个目录分别是介质根、任务正式根、Prefix 和游戏本体；即使同一卷也不能互换。
#[derive(Deserialize, Serialize, PartialEq)]
pub(super) struct Evidence {
    pub sha: String,
    pub game_id: String,
    pub folder: String,
    pub setup: String,
    pub source: String,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_entry: Option<String>,
    // 顺序与 Bound::check_roots 一致，载入回执不反查已经解析过的显示路径。
    roots: [Identity; 4],
    image: Identity,
}

pub(super) struct Bound {
    pub setup: File,
    pub cwd: File,
    pub prefix: File,
    game: File,
    stamp: super::super::transfer::Stamp,
}

fn open_setup(media: &File, relative: &str) -> io::Result<(File, File, super::super::transfer::Stamp)> {
    // 安装器路径和其他 Windows 成员使用统一规则，固定目录时不收敛违规拼写。
    manifest::validate_path(relative)?;
    let path = Path::new(relative);
    let mut cwd = media.try_clone()?;
    // 父分量逐级禁用符号链接和子挂载，固定当前层后才解析下一层。
    for part in path.parent().ok_or_else(|| bad("安装器缺少父目录"))? {
        cwd = task_cache::local_child(&cwd, part)?;
    }
    let flags = OFlags::PATH | OFlags::CLOEXEC;
    let policy = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    let pin = File::from(openat2(&cwd, path.file_name().ok_or_else(|| bad("安装器缺少文件名"))?, flags, Mode::empty(), policy)?);
    // O_PATH 不激活设备或 FIFO。只有归当前用户的单链接普通文件才允许重开。
    let stamp = super::super::transfer::Stamp::capture(&pin)?;
    let image = File::open(descriptor(&pin))?;
    Ok((image, cwd, stamp))
}

impl Bound {
    fn pin(dirs: (&File, &File), setup: &str, folder: &str) -> io::Result<Self> {
        // 介质与正式产出取自不同已认领根；游戏本体属于正式根的固定子目录。
        let (image, cwd, stamp) = open_setup(dirs.0, setup)?;
        let prefix = task_cache::local_child(dirs.1, layout::PREFIX.as_ref())?;
        let game = task_cache::local_child(dirs.1, folder.as_ref())?;
        Ok(Self { setup: image, cwd, prefix, game, stamp })
    }

    pub fn unchanged(&self) -> io::Result<()> {
        // inode 不变仍可能有等长原地覆写，确认读前后的 ctime/mtime 和大小也一致。
        if super::super::transfer::Stamp::capture(&self.setup)? != self.stamp {
            return Err(bad("安装器文件在使用期间被修改"));
        }
        Ok(())
    }

    fn check_roots(&self, pair: (&File, &File), roots: [Identity; 4]) -> io::Result<()> {
        for (dir, expected) in [pair.0, pair.1, &self.prefix, &self.game].into_iter().zip(roots) {
            if !storage_volume::matches(dir, expected)? {
                return Err(bad("安装器目录不再是已记录的对象"));
            }
        }
        Ok(())
    }

    fn digest(&self) -> io::Result<String> {
        // 先确认是受支持的 PE 安装器，再读取整个文件用于冻结摘要。
        pe::check(&self.setup)?;
        let size = self.setup.metadata()?.len();
        let sha = hash_span(&self.setup, 0..size, &|| false)?;
        self.unchanged()?;
        Ok(hex(sha))
    }
}

// 路径必须仍命名同一受管 inode；绑定 fd 本身不授权使用已被换绑的绝对路径。
pub(super) fn bound_path(file: &File) -> io::Result<PathBuf> {
    let p = fs::read_link(descriptor(file))?;
    let m = fs::symlink_metadata(&p)?;
    if (m.dev(), m.ino()) != identity(file)? {
        return Err(bad("已验证的安装路径被换绑"));
    }
    Ok(p)
}

fn declared(plan: &Plan) -> io::Result<(&str, &str, bool)> {
    // 整包下载与单个向导的源不同；分卷只按计划首卷取发布站点。
    match &plan.install {
        Install::Installer { setup, .. } => Ok((setup, setup, true)),
        Install::Archive { setup: Some(setup), parts, .. } => Ok((setup, parts.first().ok_or_else(|| bad("归档缺少首卷"))?, false)),
        _ => Err(bad("此计划未声明安装器")),
    }
}

fn source(plan: &Plan) -> io::Result<(&str, &str, Option<&str>)> {
    let (setup, member, direct) = declared(plan)?;
    // 发布源从冻结成员获得，不接收前端传入的新 URL。
    let asset = plan.assets.iter().find(|a| a.path == member).ok_or_else(|| bad("缺少安装介质成员"))?;
    // 归档的摘要覆盖原介质，不能误用为包内 exe 的摘要。
    let sha = match (&asset.hash, direct) {
        (Hash::Sha256(sha), true) => Some(sha.as_str()),
        (_, false) => None,
        _ => return Err(bad("安装器无 SHA-256 证明")),
    };
    Ok((setup, asset.urls.first().ok_or_else(|| bad("安装器缺少发布来源"))?, sha))
}

// 比对原部署的四个目录及计划，不为清理回执重新打开游戏、Prefix 或已释放的正文。
pub(in crate::server::game_install) fn retire_media(
    task: &File,
    (sha, plan): (&str, &Plan),
    roots: [[u8; 16]; 4],
) -> io::Result<Option<File>> {
    let Some(file) = task_cache::open_record(task, super::EVIDENCE.as_ref())? else {
        return Ok(None);
    };
    let data: Evidence = serde_json::from_reader(&file)?;
    let agrees = data.roots == roots.map(storage_volume::unpack);
    let (setup, _, digest) = source(plan)?;
    Ok((agrees
        && data.sha == sha
        && data.folder == plan.folder
        && data.game_id == plan.game_id
        && data.setup == setup
        && digest.is_none_or(|d| d == data.digest))
    .then_some(file))
}

impl Evidence {
    pub fn capture(
        (sha, plan): (&str, &Plan),
        dirs: (&File, &File),
        (roots, saved_image): ([Identity; 4], Option<Identity>),
    ) -> io::Result<(Self, Bound)> {
        let (setup, origin, expected) = source(plan)?;
        let bound = Bound::pin(dirs, setup, &plan.folder)?;
        bound.check_roots(dirs, roots)?;
        let image = if let Some(expected) = saved_image {
            if !storage_volume::matches(&bound.setup, expected)? {
                return Err(bad("安装器文件不再是已记录的对象"));
            }
            expected
        } else {
            identity(&bound.setup)?
        };
        let digest = bound.digest()?;
        // 单文件安装器拥有冻结的发布方摘要；包内安装器在已验证据上记录本次取证结果。
        if expected.is_some_and(|s| s != digest) {
            return Err(bad("安装器与冻结 SHA-256 不符"));
        }
        // 只向页面公开源站，地址内的临时签名和查询参数不进入回执。
        let source = url::Url::parse(origin).map_err(io::Error::other)?.origin().ascii_serialization();
        let data = Self {
            sha: sha.into(),
            game_id: plan.game_id.clone(),
            folder: plan.folder.clone(),
            setup: setup.into(),
            source,
            digest,
            prefix_entry: plan.install.prefix_entry().map(str::to_owned),
            roots,
            image,
        };
        Ok((data, bound))
    }

    pub fn bind(&self, dirs: (&File, &File), plan: &Plan) -> io::Result<Bound> {
        // 与等待确认时使用同一种取证算法，同时校验展开包内的安装器和直接下载的安装器。
        let (current, bound) = Self::capture((&self.sha, plan), dirs, (self.roots, Some(self.image)))?;
        // 等长同名替换也必须符合确认时的全部记录，不能只证明 PE 仍可运行。
        if current != *self {
            return Err(bad("安装器来源、摘要或目录身份与已确认的现场不符"));
        }
        Ok(bound)
    }
}

pub(super) fn map_drive(prefix: &File) -> io::Result<()> {
    let dos = task_cache::child(prefix, OsStr::new("dosdevices"))?;
    // 相对目标随整个任务迁移；独占建立，不猜测已有 g: 属于谁，也不覆盖悬空链接。
    rustix::fs::symlinkat("../..", &dos, "g:").map_err(|e| io::Error::other(format!("无法独占建立 G: 映射：{e}")))?;
    dos.sync_all()
}
