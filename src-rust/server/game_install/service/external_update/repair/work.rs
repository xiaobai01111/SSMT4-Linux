//! 检查提交差异和缓存后才准确认；发布失败单独结算，不会重新生成缺件计划。

use super::{
    Service, Stage, Work,
    evidence::{PublisherOnly, Site, release},
    result, running, stale, store, worker,
};
use crate::{
    logging::business,
    server::{database::Database, download::DownloadManager},
};
use rusqlite::{Connection, params};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

impl Work {
    pub(in super::super) fn cancellation(&self) -> (String, Arc<AtomicBool>) {
        (self.token.clone(), Arc::clone(&self.cancel))
    }

    pub(in super::super) fn run(
        &self,
        (service, db): (&Service, &mut Database),
        (manager, stopping): (&DownloadManager, &dyn Fn() -> bool),
    ) -> io::Result<()> {
        let stop = || stopping() || self.cancel.load(Relaxed);
        // 检查成功已提交报告；检查失败和发布完成由持有状态锁的工人结算。
        if !self.apply {
            let checked = self.check(service, db, &stop);
            let _state = service.lock()?;
            let conn = db.read_connection().map_err(io::Error::other)?;
            return checked.or_else(|error| self.check_failed(conn, stopping, &error));
        }
        let conn = db.read_connection().map_err(io::Error::other)?;
        let applied = self.apply((service, conn), (manager, &stop));
        let _state = service.lock()?;
        self.settle_apply(conn, stopping, applied)
    }

    fn check_failed(&self, db: &Connection, stopping: &dyn Fn() -> bool, error: &io::Error) -> io::Result<()> {
        // 用户取消优先于扫描出错；宿主关闭则保留受管分类，区别于证据不足。
        if self.cancel.load(Relaxed) {
            return result(db, (&self.token, "checking"), ("failed", "cancelled", None));
        }
        let kind = if error.get_ref().is_some_and(|cause| cause.is::<PublisherOnly>()) {
            "publisherOnly"
        } else if stopping() {
            "managed"
        } else {
            "insufficientEvidence"
        };
        result(db, (&self.token, "checking"), ("failed", kind, Some(&diagnostic(error))))
    }

    fn settle_apply(&self, db: &Connection, stopping: &dyn Fn() -> bool, applied: io::Result<()>) -> io::Result<()> {
        if self.cancel.load(Relaxed) {
            return result(db, (&self.token, "applying"), ("failed", "cancelled", None));
        }
        let Err(error) = applied else { return result(db, (&self.token, "applying"), ("complete", "managed", None)) };
        let phase = apply_failure_phase(&error, stopping());
        let text = diagnostic(&error);
        business::phase("game_repair", (self.row.job_id, Some(&self.row.game_id)), ("error", phase, Some(&text)));
        result(db, (&self.token, "applying"), (phase, "managed", Some(&text)))
    }

    fn check(&self, service: &Service, db: &mut Database, stop: &dyn Fn() -> bool) -> io::Result<()> {
        running(stop)?;
        let conn = db.read_connection().map_err(io::Error::other)?;
        let site = Site::open(conn, &self.row)?;
        let mut scan = service.file_samples(&self.token, Stage::Scanning);
        let (plan, mut delta, proof) = release((service, conn), (&self.row, &site), (stop, &mut scan))?;
        // 补件列表须能用固定百条页查看，不能发出界面无法展现的确认令牌。
        if delta.changes.iter().any(|change| change.path.len() >= 4096) {
            return Err(io::Error::other("目标文件路径过长，无法展示安全补回计划"));
        }
        // 扫描可能耗时，报告发出前要重新确认资源修订和安装现场。
        if service.install_source(&self.row.game_id)?.revision != proof.revision {
            return Err(stale());
        }
        let current = proof.open(conn, &self.row)?;
        drop(proof.overlay(&current, &self.row)?);
        drop(current);
        running(stop)?;
        // 先存出版本依据，保证读到 ready 的请求也一定能读到对应证明。
        store::change(
            conn,
            "UPDATE game_directory_updates SET repair_proof=?2 WHERE token=?1 AND current=1 AND phase='checking'",
            params![self.token, serde_json::to_string(&proof)?],
        )?;
        let cache = worker::freeze((&service.root, conn), &plan, &mut delta)?;
        let _state = service.lock()?;
        // 即使冻结期间收到取消，也先提交缓存身份，再取消以便回收。
        store::checked(db, (&self.token, &plan), (&delta, cache.as_ref()))?;
        if self.cancel.load(Relaxed) {
            // 即使零差异会直接成为 complete，取消也必须覆盖本轮刚发布的摘要。
            let conn = db.read_connection().map_err(io::Error::other)?;
            let phase = if delta.changes.is_empty() { "complete" } else { "ready" };
            result(conn, (&self.token, phase), ("failed", "cancelled", None))?;
        }
        Ok(())
    }
}

// 区分失去信任与暂不可用，槽内已完成文件不因网络或 I/O 中断丢失。
fn apply_failure_phase(error: &io::Error, stopping: bool) -> &'static str {
    // 证据变化须重检；其他失败（包括宿主退出）继续保留原令牌。
    match error.kind() {
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData | io::ErrorKind::AlreadyExists if !stopping => "failed",
        _ => "interrupted",
    }
}

fn diagnostic(error: &io::Error) -> String {
    let text = error.to_string();
    // 截在 UTF-8 边界且限制轮询回包的大小。
    text[..text.floor_char_boundary(2048)].to_owned()
}
