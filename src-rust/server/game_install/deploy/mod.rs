//! 游戏安装发布的本地半程。服务每个任务只派一个写者；
//! 交互等待与终态重放不持有下载槽。

mod baseline;
mod block_index;
mod cache;
mod disk;
mod journal;
mod patcher_pak;
mod prepare;
mod product;
mod publish;
mod receipt;
mod seal;

use super::{
    layout,
    manifest::{Install, Plan},
    task_record,
};
use crate::server::{
    filesystem::{UserDirs, descriptor},
    task_cache,
};
pub(super) use cache::CacheDeployment;
pub(super) use disk::{regular, relocate, staged_name};
use journal::{Journal, Step};
pub(crate) use publish::needs_settlement;
use std::{
    fmt,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const CANDIDATE: &str = "candidate";

// Direct 只表示已生成可发布的树；
// 两种分支都未在这个返回点登记成功。
pub(crate) enum Prepared {
    Direct,
    Installer,
}

fn conflict(what: impl fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("游戏部署凭据或目录冲突：{what}"))
}

impl Prepared {
    pub(super) fn next_phase(self) -> &'static str {
        match self {
            Self::Direct => "publishing",
            Self::Installer => "awaiting_installer",
        }
    }
}

pub(crate) struct Deployment<'a> {
    // 身份来自一次接单；不向桌面或向导公开候选描述符。
    pub(super) report: super::progress::Report<'a>,
    plan: &'a Plan,
    sha: &'a str,
    id: i64,
    name: String,
    cache: PathBuf,
    task: File,
    games: File,
}

impl Deployment<'_> {
    pub(crate) fn open<'a>(id: i64, plan: &'a Plan, sha: &'a str) -> io::Result<Deployment<'a>> {
        layout::check_folder(&plan.folder)?;
        let dirs = UserDirs::current()?;
        let data = dirs.open_data_dir()?;
        dirs.open_config_dir(&data)?;
        let records = task_cache::local_child(&data, "cache".as_ref())?;
        let task = task_cache::local_child(&records, id.to_string().as_ref())?;
        let games = task_cache::child(&data, "Game".as_ref())?;
        let cache = dirs.data_dir().join("cache");
        // 尽早识别不能原子改名的布局，不尝试跨卷逐文件覆盖。
        if task.metadata()?.dev() != games.metadata()?.dev() {
            return Err(io::Error::from_raw_os_error(libc::EXDEV));
        }
        let d = Deployment { report: &|_| {}, plan, sha, id, name: id.to_string(), cache, task, games };
        d.attached()?;
        Ok(d)
    }

    // 重开数字路径也必须回到同一对象；
    // 仅检查路径前缀无法发现上层目录被整体移动。
    fn attached(&self) -> io::Result<()> {
        let data = UserDirs::current()?.open_data_dir()?;
        let cache = task_cache::local_child(&data, "cache".as_ref())?;
        disk::checked_live((&cache, &self.name), &self.task)?;
        disk::checked_live((&data, "Game"), &self.games)?;
        self.check_header()
    }

    fn check_header(&self) -> io::Result<()> {
        #[derive(serde::Deserialize)]
        struct Header {
            plan_sha256: Option<String>,
        }
        let h: Header = task_record::load(self.id, &self.task)?.ok_or_else(|| conflict("缺少父任务"))?;
        if h.plan_sha256.as_deref() != Some(self.sha) {
            return Err(conflict("父任务或冻结计划"));
        }
        Ok(())
    }

    fn interactive(&self) -> bool {
        matches!(&self.plan.install, Install::Installer { .. } | Install::Archive { setup: Some(_), .. })
    }

    // 查询已运行现场不能创建新凭据。
    // 只有已验传输入场时的 prepare 能建立它。
    fn journal(&self) -> io::Result<Journal> {
        Journal::load(self)?.ok_or_else(|| conflict("缺少 deploy.json"))
    }

    // 正式路径在 rename 完成前缺失是正常情况；
    // 存在却不是候选身份则一定冲突。
    fn final_dir(&self, j: &Journal) -> io::Result<File> {
        disk::checked((&self.games, &self.name), j.candidate.inode)
    }

    fn place_final(&self, j: &Journal) -> io::Result<File> {
        self.attached()?;
        disk::relocate((&self.task, CANDIDATE), (&self.games, &self.name), j.candidate.inode)
    }

    fn pair(&self, root: &File, j: &Journal) -> io::Result<(File, File)> {
        // 将目录深度和类型交给安全打开；这里只白名单逐个正式根子项。
        for item in fs::read_dir(descriptor(root))? {
            let name = item?.file_name();
            self.check_root_entry(root, j, &name)?;
        }
        let game = disk::checked((root, &self.plan.folder), j.game)?;
        let prefix = disk::checked((root, layout::PREFIX), j.prefix)?;
        Ok((game, prefix))
    }

    fn check_root_entry(&self, root: &File, j: &Journal, name: &std::ffi::OsStr) -> io::Result<()> {
        // 目录名本身不授予权限；正式收据和旧索引必须有本次部署记录。
        if name == self.plan.folder.as_str() || name == layout::PREFIX {
            return Ok(());
        }
        self.check_metadata_entry(root, j, name)
    }

    fn check_metadata_entry(&self, root: &File, j: &Journal, name: &std::ffi::OsStr) -> io::Result<()> {
        // 先按常量名分流，只有 cache 条目需要查看已经持久化的改名意图。
        if name == layout::RECEIPT {
            return j.receipt.is_some().then_some(()).ok_or_else(|| conflict(layout::RECEIPT));
        }
        if name == super::verification::INDEX {
            return j.integrity.is_some().then_some(()).ok_or_else(|| conflict(super::verification::INDEX));
        }
        let digest = j.integrity.as_ref().map(|index| index.digest.as_str());
        if name == "cache" && super::installed_metadata::owns_cache(self.id, root, (self.sha, digest))? {
            return Ok(());
        }
        Err(conflict(name.to_string_lossy()))
    }

    // 向导在最终位置初始化容器。预留时必须为空，运行后绝不能再检查或重置为空。
    fn empty_pair(&self, root: &File, j: &Journal) -> io::Result<()> {
        let (game, prefix) = self.pair(root, j)?;
        disk::empty(&game)?;
        disk::empty(&prefix)
    }

    // entry 是冻结计划指定的相对路径；
    // 绝不扫描目录挑一个看起来像主程序的 EXE。
    fn entry(&self, game: &File) -> io::Result<File> {
        let name = &self.plan.entry;
        disk::regular(game, Path::new(name)).map_err(|e| io::Error::new(e.kind(), format!("核对游戏入口 {name}：{e}")))
    }

    fn check_direct(&self, root: &File, j: &Journal) -> io::Result<()> {
        let (game, prefix) = self.pair(root, j)?;
        disk::empty(&prefix)?;
        self.entry(&game)?;
        j.seal_matches((&game, j.game))
    }

    // 独立监督进程只获得最终根，不可借此进入创建或覆盖分支。
    pub(crate) fn reserved(&self) -> io::Result<File> {
        let j = self.journal()?;
        if !matches!(j.step, Step::Reserved | Step::InstallerReady) {
            return Err(conflict("未预留向导位置"));
        }
        let root = self.final_dir(&j)?;
        self.pair(&root, &j)?;
        Ok(root)
    }

    pub(crate) fn media(&self) -> io::Result<File> {
        let j = self.journal()?;
        if !matches!(j.step, Step::Reserved | Step::InstallerReady) {
            return Err(conflict("尚无可运行的介质"));
        }
        let media = j.media_root(self)?;
        // 重开确认页时不能只核 setup 而允许相邻的数据包被改写。
        j.seal_matches((&media, j.media_identity()))?;
        Ok(media)
    }
}
