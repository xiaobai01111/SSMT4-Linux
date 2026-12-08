//! 发布只消耗确认过的缺件；重试可少补已完成的成员，不得扩大范围。

use super::{Proof, RepairScan, Service, Stage, Work, external_update, running, stale, store, worker};
use crate::server::{
    database::first_column,
    download::DownloadManager,
    game_install::{
        external_update::{Change, Delta, StagedMedia},
        manifest::Plan,
    },
};
use rusqlite::Connection;
use std::io;

struct Publication<'a> {
    // 热路径复用同一业务连接；每次打开时仍重新核对登记及原目录身份。
    work: &'a Work,
    service: &'a Service,
    db: &'a Connection,
    stop: &'a dyn Fn() -> bool,
    proof: Proof,
}

impl Work {
    pub(super) fn apply(
        &self,
        (service, db): (&Service, &Connection),
        (manager, stop): (&DownloadManager, &dyn Fn() -> bool),
    ) -> io::Result<()> {
        // 只从令牌读取检查保存的证据，不从客户端参数或当前清单重建。
        running(stop)?;
        let proof: String = db
            .query_row("SELECT repair_proof FROM game_directory_updates WHERE token=?1 AND repair='managed'", [&self.token], first_column)
            .map_err(io::Error::other)?;
        let proof = serde_json::from_str(&proof)?;
        Publication { work: self, service, db, stop, proof }.run(manager)
    }
}

impl Publication<'_> {
    fn run(&self, manager: &DownloadManager) -> io::Result<()> {
        let Self { work, service, db, stop, ref proof } = *self;
        let site = proof.open(db, &work.row)?;
        // 下载前排除原盘脱离、规则换版等问题，不耗费网络取得无法写入的正文。
        drop(proof.overlay(&site, &work.row)?);
        if service.install_source(&work.row.game_id)?.revision != proof.revision {
            return Err(stale());
        }
        let (cache, delta, retry) = store::load(db, &work.token)?;
        // 缓存身份取自冻结记录，打开介质时也要防止同名替换。
        let media = worker::open_media(&service.root, &cache)?;
        external_update::check_missing((&site.body, media.plan()), &delta, retry)?;
        let mut network = service.samples(&work.token, Stage::Downloading);
        let staged = media.stage((manager, stop), &delta, &mut |done, total| network((done, total), "", None))?;

        // 下载期间资源可以刷新；从复核到最后一次盘上确认保持这一代资源的读锁。
        let source = service.install_source(&work.row.game_id)?;
        if source.revision != proof.revision {
            return Err(stale());
        }
        let next = self.recheck(media.plan(), &delta, retry)?;
        self.publish((&delta, &next), (&staged, media.plan(), retry))?;
        self.verify(media.plan(), &delta)?;
        drop(source);
        running(stop)
    }

    fn recheck(&self, plan: &Plan, delta: &Delta, retry: bool) -> io::Result<Delta> {
        let row = &self.work.row;
        let site = self.proof.open(self.db, row)?;
        let overlay = self.proof.overlay(&site, row)?;
        let mut scan = self.service.file_samples(&self.work.token, Stage::Rechecking);
        let RepairScan::Match(next) = external_update::repair_scan((&site.body, plan), (self.stop, overlay.as_ref()), &mut scan)? else {
            return Err(stale());
        };
        // 首次发布要求差异和父目录完全一致；重试也须在第一次写入前排除一切新增缺件。
        if !retry && *delta != next {
            return Err(stale());
        }
        for change in &next.changes {
            frozen_change(delta, change.index)?;
        }
        Ok(next)
    }

    fn publish(&self, (delta, next): (&Delta, &Delta), (staged, plan, retry): (&StagedMedia<'_>, &Plan, bool)) -> io::Result<()> {
        let work = self.work;
        let total = next.changes.len() as u64;
        let mut writing = self.service.samples(&work.token, Stage::Writing);
        for (i, item) in next.changes.iter().enumerate() {
            running(self.stop)?;
            let change = frozen_change(delta, item.index)?;
            // 重组可能耗时，完成后再打开当前登记，而不是沿用复核时的目录句柄。
            let file = staged.open(change)?;
            let site = self.proof.open(self.db, &work.row)?;
            // 首项写入前提交标记，后续才能用原授权续作而不是重新确认差异。
            if i == 0 && !retry {
                store::mark_publishing(self.db, &work.token)?;
            }
            writing((i as u64, total), &change.path, None);
            external_update::publish_missing(
                (&site.body, plan),
                (change, &file),
                (self.stop, || {
                    let _attached = self.proof.open(self.db, &work.row)?;
                    Ok(())
                }),
            )?;
            writing((i as u64 + 1, total), &change.path, None);
        }
        Ok(())
    }

    fn verify(&self, plan: &Plan, delta: &Delta) -> io::Result<()> {
        running(self.stop)?;
        let mut verify = self.service.file_samples(&self.work.token, Stage::Verifying);
        let row = &self.work.row;
        let output = self.proof.open(self.db, row)?;
        // 已完成的缺件不会再写一遍，但不能因为本次未写就跳过核对。
        external_update::verify_repaired((&output.body, plan), delta, (self.stop, &mut verify))?;
        // 读完旧句柄也可能已经换盘，登记完成前还要核对当前树。
        let _attached = self.proof.open(self.db, row)?;
        Ok(())
    }
}

fn frozen_change(delta: &Delta, index: usize) -> io::Result<&Change> {
    // 缺件页按原目标序号冻结；不靠路径重选内容或沿用新一轮扫描的父目录证据。
    let index = delta.changes.binary_search_by_key(&index, |change| change.index).map_err(|_| stale())?;
    Ok(&delta.changes[index])
}
