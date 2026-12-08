//! 准备、移动正文、运行向导和登记是独立屏障。
//! 日志绑定两个活动根，不能跨任务复制重放。

use super::{
    CANDIDATE, Deployment, conflict,
    disk::{self, Id, Slot},
    seal::Seal,
};
use crate::server::{
    download::object_identity,
    filesystem::storage_volume,
    game_install::{
        layout::{MEDIA, PREFIX},
        manifest::Install,
    },
    task_cache,
};
use rustix::fs::{Mode, mkdirat};
use serde::{Deserialize, Serialize};
use std::{fs::File, io};

pub(super) const JOURNAL: &str = "deploy.json";
pub(super) const UNPACKED: &str = "installer-media";

// Sealed 之后不得重新提取或创建替代目录，Reserving 允许两端任意一端持有已记载的 inode。
#[derive(Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Step {
    Building,
    Extracting,
    // 分包输出已落盘。只能继续无覆盖移动，不可清除已移入的独立文件。
    Merging,
    Sealed,
    Reserving,
    Reserved,
    DirectReady,
    InstallerReady,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Journal {
    // 同时核对任务内容和授权边界；
    // 仅相同 sha 不能把另一任务的候选变为本任务的。
    id: i64,
    sha: String,
    task: Id,
    games: Id,
    pub candidate: Slot,
    pub prefix: Id,
    pub game: Id,
    pub media: Id,
    pub unpacked: Option<Slot>,
    pub receipt: Option<super::receipt::Proof>,
    // 旧宿主的发布重放仍可结算，但不允许根据后来看到的产物补签基线。
    #[serde(default)]
    pub needs_index: bool,
    pub integrity: Option<super::baseline::Baseline>,
    pub step: Step,
    pub seal: Option<Seal>,
}

fn exclusive(parent: &File, name: &str) -> io::Result<Id> {
    mkdirat(parent, name, Mode::RWXU)?;
    object_identity(&task_cache::local_child(parent, name.as_ref())?)
}

impl Journal {
    pub fn start(d: &Deployment<'_>) -> io::Result<Self> {
        let media = object_identity(&task_cache::local_child(&d.task, MEDIA.as_ref())?)?;
        let (candidate, root) = Slot::stage(&d.task)?;
        // 文件树不预建游戏子目录；
        // 稍后一次同卷改名就能放入完整正文。
        let prefix = exclusive(&root, PREFIX)?;
        let game = if matches!(d.plan.install, Install::Files {}) { media } else { exclusive(&root, &d.plan.folder)? };
        let unpacked = match &d.plan.install {
            Install::Archive { setup: Some(_), .. } => Some(Slot::stage(&d.task)?.0),
            _ => None,
        };
        root.sync_all()?;
        let journal = Self {
            id: d.id,
            sha: d.sha.to_owned(),
            task: object_identity(&d.task)?,
            games: object_identity(&d.games)?,
            candidate,
            prefix,
            game,
            media,
            unpacked,
            step: Step::Building,
            seal: None,
            receipt: None,
            needs_index: true,
            integrity: None,
        };
        // 只有凭据同步成功，才能认领 candidate 名称，或向任何候选写入正文。
        journal.save(d)?;
        Ok(journal)
    }

    pub fn load(d: &Deployment<'_>) -> io::Result<Option<Self>> {
        d.attached()?;
        let Some(j) = task_cache::load::<Self>(&d.task, JOURNAL.as_ref())? else {
            return Ok(None);
        };
        j.check_owner((d.id, d.sha), (&d.task, &d.games))?;
        Ok(Some(j))
    }

    // 只读盘点和发布重放用相同的两个根及计划摘要核对日志。
    pub(super) fn check_owner(&self, (id, sha): (i64, &str), (task, games): (&File, &File)) -> io::Result<()> {
        if self.id != id
            || self.sha != sha
            || !storage_volume::matches_packed(task, self.task)?
            || !storage_volume::matches_packed(games, self.games)?
        {
            return Err(conflict(JOURNAL));
        }
        Ok(())
    }

    pub fn save(&self, d: &Deployment<'_>) -> io::Result<()> {
        d.attached()?;
        task_cache::save(&d.task, JOURNAL.as_ref(), self)
    }

    pub fn advance(&mut self, d: &Deployment<'_>, step: Step) -> io::Result<()> {
        self.step = step;
        self.save(d)
    }

    // 只有两种已经完成交接的磁盘状态可直接返回；
    // 其余从各自屏障继续。
    pub fn prepared(&self) -> Option<super::Prepared> {
        match self.step {
            Step::DirectReady => Some(super::Prepared::Direct),
            Step::InstallerReady => Some(super::Prepared::Installer),
            _ => None,
        }
    }

    // 规范暂存名与随机名的转换也可能被中断，且不允许接管已有 candidate。
    pub fn mount(&self, d: &Deployment<'_>) -> io::Result<File> {
        self.candidate.place(&d.task, CANDIDATE)
    }

    pub fn media_root(&self, d: &Deployment<'_>) -> io::Result<File> {
        // 向导验证依赖全部相邻介质与 setup 来自同一次解码，而非重新解析某个磁盘路径。
        let name = if self.unpacked.is_some() { UNPACKED } else { MEDIA };
        disk::checked((&d.task, name), self.media_identity())
    }

    pub fn media_identity(&self) -> Id {
        self.unpacked.as_ref().map_or(self.media, |slot| slot.inode)
    }

    pub fn wizard_roots(&self) -> [Id; 4] {
        [self.media_identity(), self.candidate.inode, self.prefix, self.game]
    }

    pub fn seal_matches(&self, (root, expected): (&File, Id)) -> io::Result<()> {
        // 封印不替代内容证明；仅在完成内容验收且记录同步后才存在。
        let seal = self.seal.ok_or_else(|| conflict("缺少树封印"))?;
        if super::seal::tree((root, Some(expected)), false)? != seal {
            return Err(conflict("已验树的内容或名称已变"));
        }
        Ok(())
    }
}
