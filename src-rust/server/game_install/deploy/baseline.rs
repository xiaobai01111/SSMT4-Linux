//! 候选封印、校验清单和登记各司其职：前者防止重放换绑，
//! 后两者独立于日后清理的下载缓存。

use super::{
    Deployment, conflict, disk,
    journal::{Journal, Step},
    product::{self, Entry},
    receipt::Proof,
    seal::{self, Seal},
};
use crate::server::game_install::progress::Stage;
use crate::server::game_install::{
    archive::WrittenFiles,
    manifest::{Install, Plan},
    progress::Meter,
    transfer::Stamp,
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
    // 只封印选中的 C: 文件；旧日志没有该字段，继续使用游戏正文入口。
    #[serde(skip_serializing_if = "Option::is_none")]
    prefix_product: Option<Stamp>,
}

impl Deployment<'_> {
    pub(super) fn seal_blocks(&self, j: &mut Journal, game: &File, written: WrittenFiles<'_>) -> io::Result<Seal> {
        let mut meter = Meter::start(self.report, Stage::Indexing, (Some(written.len()), self.plan.install.unpacked_bytes()));
        let (staged, digest, seal) =
            self.write_index(|out| super::block_index::capture(out, ((game, Some(j.game)), written), &mut meter))?;
        // 调用者在同一次 Sealed 日志写入中提交索引和封印，
        // 中断前的临时文件没有发布权。
        j.integrity = Some(Baseline { staged, digest, product: Some(seal), prefix_product: None });
        Ok(seal)
    }

    pub(super) fn seal_patcher(&self, j: &mut Journal, game: &File, packs: &[super::super::manifest::Pak]) -> io::Result<Seal> {
        let mut meter = Meter::start(self.report, Stage::Hashing, (None, None));
        let (staged, digest, seal) =
            self.write_index(|out| super::patcher_pak::capture((out, &mut meter), (game, j.game), (&self.plan.assets, packs)))?;
        // 有官方产物摘要的树只有在整体验收后才能成为安装时基线。
        j.integrity = Some(Baseline { staged, digest, product: Some(seal), prefix_product: None });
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

    fn write_members(
        &self,
        out: &mut IndexWriter<'_>,
        (game, prefix, expected): (&File, &File, disk::Id),
    ) -> io::Result<(Option<Seal>, Option<Stamp>)> {
        if !matches!(self.plan.install, Install::Files {}) {
            let mut meter =
                Meter::start(self.report, Stage::Hashing, (None, self.plan.install.unpacked_bytes().filter(|_| !self.interactive())));
            let (seal, prefix) = Entry::from_plan(self.plan).capture((game, prefix, Some(expected)), (out, &mut meter))?;
            return Ok((Some(seal), prefix));
        }
        // 直装内容已由交接凭据证明，
        // 此处仅投影冻结的来源约束，不重读几十 GiB 正文。
        let mut meter = Meter::start(self.report, Stage::Indexing, (Some(self.plan.assets.len()), None));
        for a in &self.plan.assets {
            out.member(a.into())?;
            meter.add(1, 0);
        }
        meter.flush();
        Ok((None, None))
    }

    fn stage_index(&self, j: &mut Journal, (game, prefix): (&File, &File)) -> io::Result<()> {
        let (staged, digest, (product, prefix_product)) = self.write_index(|out| {
            let (product, prefix_product) = self.write_members(out, (game, prefix, j.game))?;
            // 在暂存文件移交前检查解码封印。
            // 若已被更改，临时索引直接释放。
            if !self.interactive() && product.is_some() && product != j.seal {
                return Err(conflict("解包产物与原封印不符"));
            }
            Ok((product, prefix_product))
        })?;
        j.integrity = Some(Baseline { staged, digest, product, prefix_product });
        j.save(self)
    }

    pub(super) fn direct_index(&self, j: &mut Journal, roots: (&File, &File)) -> io::Result<()> {
        if j.needs_index && j.integrity.is_none() {
            self.stage_index(j, roots)?;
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
        let (game, prefix) = self.pair(&self.final_dir(&j)?, &j)?;
        self.stage_index(&mut j, (&game, &prefix))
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

    pub(super) fn prefix_product<'a>(&self, plan: &'a Plan) -> io::Result<Option<(&'a str, &Stamp)>> {
        let Some(stamp) = self.integrity.as_ref().and_then(|index| index.prefix_product.as_ref()) else {
            return Ok(None);
        };
        let path = plan.install.prefix_entry().ok_or_else(|| conflict("前缀入口不在冻结计划中"))?;
        Ok(Some((path, stamp)))
    }

    pub(super) fn product_unchanged(&self, plan: &Plan, (game, prefix): (&File, &File)) -> io::Result<bool> {
        let Some(index) = self.baseline()? else {
            return Ok(false);
        };
        if index.product != Some(seal::tree((game, Some(self.game)), false)?) {
            return Err(conflict("向导完成后游戏文件已变更"));
        }
        if let Some((path, stamp)) = self.prefix_product(plan)? {
            product::check_prefix(prefix, path, stamp)?;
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

#[cfg(test)]
mod tests {
    use super::Baseline;

    #[test]
    fn old_baseline_has_no_prefix_choice() -> serde_json::Result<()> {
        let (file, product) = ([0_u8; 16], [1_u8; 32]);
        // 原日志没有选根字段，正文封印和索引文件身份仍可读取。
        let old = serde_json::json!({
            "staged": {"initial": ".game-receipt-0123456789abcdef", "file": file},
            "digest": "sha256",
            "product": product,
        });
        let baseline: Baseline = serde_json::from_value(old)?;
        assert_eq!(baseline.product, Some(product));
        assert!(baseline.prefix_product.is_none());
        Ok(())
    }
}
