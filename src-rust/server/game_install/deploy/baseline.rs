//! 候选封印、校验清单和登记各司其职：前者防止重放换绑，
//! 后两者独立于日后清理的下载缓存。

use super::{
    Deployment, conflict,
    journal::{Journal, Step},
    product::Entry,
    receipt::Proof,
    seal::{self, Seal},
};
use crate::server::game_install::progress::Stage;
use crate::server::game_install::{
    archive::WrittenFiles,
    manifest::Install,
    progress::Meter,
    verification::{INDEX, IndexWriter},
};
use serde::{Deserialize, Serialize};
use std::{fs::File, io};

#[derive(Serialize, Deserialize)]
// 只有第三方产物另外记录整树封印；
// 直装沿用下载交接时生成的封印。
pub(super) struct Baseline {
    pub(super) staged: Proof,
    pub(super) digest: String,
    product: Option<Seal>,
}

impl Deployment<'_> {
    pub(super) fn seal_blocks(&self, j: &mut Journal, game: &File, written: WrittenFiles<'_>) -> io::Result<Seal> {
        let mut meter = Meter::start(self.report, Stage::Indexing, (Some(written.len()), self.plan.install.unpacked_bytes()));
        let (staged, digest, seal) = self.write_index(|out| super::block_index::capture(out, (game, written), &mut meter))?;
        // 调用者在同一次 Sealed 日志写入中提交索引和封印，
        // 中断前的临时文件没有发布权。
        j.integrity = Some(Baseline { staged, digest, product: Some(seal) });
        Ok(seal)
    }

    fn write_index<T>(&self, write: impl FnOnce(&mut IndexWriter<'_>) -> io::Result<T>) -> io::Result<(Proof, String, T)> {
        let (staged, (digest, result)) = Proof::stage(&self.task, |file| {
            let mut out = IndexWriter::start(file, (self.id, &self.plan.game_id, self.sha))?;
            let result = write(&mut out)?;
            Ok((out.finish()?, result))
        })?;
        Ok((staged, digest, result))
    }

    fn write_members(&self, out: &mut IndexWriter<'_>, game: &File) -> io::Result<Option<Seal>> {
        if !matches!(self.plan.install, Install::Files {}) {
            let mut meter =
                Meter::start(self.report, Stage::Hashing, (None, self.plan.install.unpacked_bytes().filter(|_| !self.interactive())));
            return Entry::from_plan(self.plan).capture(out, game, &mut meter).map(Some);
        }
        // 直装内容已由交接凭据证明，
        // 此处仅投影冻结的来源约束，不重读几十 GiB 正文。
        let mut meter = Meter::start(self.report, Stage::Indexing, (Some(self.plan.assets.len()), None));
        for a in &self.plan.assets {
            out.member(a.into())?;
            meter.add(1, 0);
        }
        meter.flush();
        Ok(None)
    }

    fn stage_index(&self, j: &mut Journal, game: &File) -> io::Result<()> {
        let (staged, digest, product) = self.write_index(|out| {
            let product = self.write_members(out, game)?;
            // 在暂存文件移交前检查解码封印。
            // 若已被更改，临时索引直接释放。
            if !self.interactive() && product.is_some() && product != j.seal {
                return Err(conflict("解包产物与原封印不符"));
            }
            Ok(product)
        })?;
        j.integrity = Some(Baseline { staged, digest, product });
        j.save(self)
    }

    pub(super) fn direct_index(&self, j: &mut Journal, game: &File) -> io::Result<()> {
        if j.needs_index && j.integrity.is_none() {
            self.stage_index(j, game)?;
        }
        Ok(())
    }

    // 由仍持有专属执行锁的监督助手在向导退出零时调用；
    // 退出回执只能在产物基线持久化之后出现。
    // 恢复宿主不执行此方法，因此向导完成后被玩家更改的内容永远不会变成新的原始校验值。
    pub(crate) fn capture_installer_product(&self) -> io::Result<()> {
        let mut j = self.journal()?;
        if !self.interactive() || j.step != Step::InstallerReady {
            return Err(conflict("缺少向导执行授权"));
        }
        if !j.needs_index {
            return Ok(());
        }
        if j.integrity.is_some() {
            return Err(conflict("已记录此向导的产物基线"));
        }
        let (game, _) = self.pair(&self.final_dir(&j)?, &j)?;
        self.stage_index(&mut j, &game)
    }
}

impl Journal {
    // 只有旧格式日志可以没有索引；
    // 新安装中断时不降级到无凭据成功。
    fn baseline(&self) -> io::Result<Option<&Baseline>> {
        if self.needs_index && self.integrity.is_none() {
            return Err(conflict("缺少安装时记录的校验基线"));
        }
        Ok(self.integrity.as_ref())
    }

    pub(super) fn product_unchanged(&self, game: &File) -> io::Result<bool> {
        let Some(index) = self.baseline()? else {
            return Ok(false);
        };
        if index.product != Some(seal::tree(game, false)?) {
            return Err(conflict("向导完成后游戏文件已变更"));
        }
        Ok(true)
    }

    pub(super) fn index_source(&self, (task, root): (&File, &File)) -> io::Result<Option<(File, &str)>> {
        let Some(index) = self.baseline()? else {
            return Ok(None);
        };
        // 新流程从任务暂存读取；旧版已经移进了正式根，只兼容原收据指向的同一 inode。
        let file = match index.staged.staged_file(task) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => index.staged.bound_file(root, INDEX)?,
            result => result?,
        };
        Ok(Some((file, &index.digest)))
    }
}
