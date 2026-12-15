//! 改名/原位验收之后只重放结算，不逆转已发布的目录，也不把数据库失败写成安装失败历史。

use super::{
    CANDIDATE, Deployment, conflict, disk,
    journal::{Journal, Step},
    product, receipt,
};
use crate::server::{
    download::hash_span,
    game_install::{
        installed_metadata,
        installer::{self, Observation},
        manifest::Install,
        registry,
        service::{Publication, prepare_retirement},
        transfer::Stamp,
    },
};
use std::{fs::File, io};

#[derive(Debug, thiserror::Error)]
#[error("游戏文件已发布，等待重放结算：{0}")]
struct Settlement(#[source] io::Error);

// 服务用类型而非本地化错误消息识别只可继续结算的故障。
fn pending(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), Settlement(error))
}

pub(crate) fn needs_settlement(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause| cause.is::<Settlement>())
}

impl Deployment<'_> {
    fn settle(&self, j: &Journal, summary: &Publication) -> io::Result<()> {
        self.attached()?;
        let root = self.final_dir(j)?;
        let (game, prefix) = self.pair(&root, j)?;
        if let Some((path, stamp)) = j.prefix_product(self.plan)? {
            product::check_prefix(&prefix, path, stamp)?;
        } else {
            self.entry(&game)?;
        }
        let entry = receipt::check(self, &root, j)?;
        // 旧部署可从原根索引重放；新部署保留暂存源直到回收凭据已准备完。
        let source = j.index_source((&self.task, &root))?;
        let integrity = source.as_ref().map(|(file, sha)| (file, *sha));
        let archive = installed_metadata::archive((self.id, self.sha), (&self.task, &root), integrity);
        archive.map_err(|e| io::Error::new(e.kind(), format!("归档已安装校验凭据：{e}")))?;
        let retirement = prepare_retirement(self.id, summary);
        retirement.map_err(|e| io::Error::new(e.kind(), format!("保存已发布任务的回收凭据：{e}")))?;
        // 磁盘收据和父目录都已同步，库层在同一个事务里安装登记及成功历史。
        let body = crate::server::game_install::uninstall::body_id(&root, &game)?;
        registry::complete(
            (self.id, &summary.stages),
            self.plan,
            registry::Binding { plan_sha: self.sha, integrity: integrity.map(|(_, sha)| sha), body, entry: &entry },
        )
    }

    pub(in crate::server::game_install) fn publish(&self, summary: &Publication) -> io::Result<()> {
        let j = self.journal()?;
        if self.interactive() || j.step != Step::DirectReady {
            return Err(conflict("候选尚未完成验收"));
        }
        let candidate = disk::checked((&self.task, CANDIDATE), j.candidate.inode);
        match candidate {
            Ok(dir) => {
                self.check_direct(&dir, &j)?;
                receipt::check(self, &dir, &j)?;
                self.rename_candidate(&j)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.replay_rename(&j)?,
            Err(e) => return Err(e),
        }
        self.settle(&j, summary).map_err(pending)
    }

    fn rename_candidate(&self, j: &Journal) -> io::Result<()> {
        match self.place_final(j) {
            Ok(_) => Ok(()),
            // 只有真正完成本任务改名的 inode 可以把后续同步失败变为可重放，而非掩盖 EEXIST。
            Err(error) if self.final_dir(j).is_ok() => Err(pending(error)),
            Err(error) => Err(error),
        }
    }

    fn replay_rename(&self, j: &Journal) -> io::Result<()> {
        let root = self.final_dir(j)?;
        // 崩溃后不重新解包；
        // 仍须确认已发布树及原收据，不按正式目录名称冒认成功。
        self.check_direct(&root, j)?;
        receipt::check(self, &root, j)?;
        self.task.sync_all().map_err(pending)?;
        self.games.sync_all().map_err(pending)
    }

    fn verify_product(&self, game: &File) -> io::Result<()> {
        let expected = match &self.plan.install {
            Install::Installer { entry_sha256, .. } | Install::Archive { entry_sha256: Some(entry_sha256), .. } => entry_sha256,
            _ => return Err(conflict("安装产物无预期摘要")),
        };
        let file = self.entry(game)?;
        // 在同一文件描述符上读取和散列，随后用路径重开证明产物未在验收期间被换绑。
        let before = Stamp::capture(&file)?;
        let digest = hash_span(&file, 0..file.metadata()?.len(), &|| false)?;
        let matches = expected
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .zip(digest)
            .all(|(pair, byte)| std::str::from_utf8(pair).ok().and_then(|s| u8::from_str_radix(s, 16).ok()) == Some(byte));
        if !matches || expected.len() != 64 || before != Stamp::capture(&self.entry(game)?)? {
            return Err(conflict(format!("向导产物 {} 与声明的 SHA-256 不符", self.plan.entry)));
        }
        Ok(())
    }

    pub(in crate::server::game_install) fn finish_installer(&self, attempt: &str, summary: &Publication) -> io::Result<()> {
        let mut j = self.journal()?;
        if !self.interactive() || j.step != Step::InstallerReady {
            return Err(conflict("未确认安装向导"));
        }
        // 进程消失、目标出现或有一条其他尝试的回执，
        // 都不能代替本次监督进程的退出零回执。
        if !matches!(installer::observe((self.id, self.sha), attempt)?, Observation::Exited(0)) {
            return Err(conflict("本次向导未正常退出，未登记"));
        }
        let root = self.final_dir(&j)?;
        let (game, prefix) = self.pair(&root, &j)?;
        // 新向导凭监督助手写入的完整基线；
        // 旧宿主留下的退出回执只能按原入口验收结算。
        if !j.product_unchanged(self.plan, (&game, &prefix))? {
            self.verify_product(&game)?;
        }
        // Wine 的容器可能合法包含指向外部的盘符链接；
        // 按持有的文件系统同步，不递归跟随这些链接。
        rustix::fs::syncfs(&root)?;
        receipt::install(self, &root, &mut j)?;
        self.settle(&j, summary).map_err(pending)
    }
}
