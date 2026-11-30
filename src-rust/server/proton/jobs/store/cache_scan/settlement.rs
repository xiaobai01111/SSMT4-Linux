//! 组件的永久结算以只读安装历史为准；仅见磁盘阶段不能越过发布屏障。

use super::{File, Inventory, Job, Path, Usage, history, io, open_existing};
use crate::server::proton::registry;

pub(super) fn usage((job, file): (&Job, &File), root: &Path, out: &mut Inventory) -> Usage {
    match job.phase.as_str() {
        "publishing" | "failed" | "cancelled" => match released(job, root, out) {
            Ok(true) => Usage::Released(released_at(job, file)),
            Ok(false) => Usage::RecoveryRequired,
            Err(error) => {
                out.issues.push(format!("{} 任务 {}：{error}", job.kind.label(), job.id));
                Usage::RecoveryRequired
            }
        },
        _ => Usage::InUse,
    }
}

fn released(job: &Job, root: &Path, out: &Inventory) -> io::Result<bool> {
    let db = out.database().ok_or_else(|| out.database_error())?;
    // 使用不可见的原始历史行。界面清历史不会解除磁盘归属凭据。
    let Some(done) = history::lookup(db, job.id)? else {
        return Ok(false);
    };
    let complete = job.phase == "publishing";
    let expected = if complete { "complete" } else { &job.phase };
    let (name, size) = job.display();
    if !done.component(job.kind, &job.release_id)
        || done.phase != expected
        || done.name != name
        || done.total != size
        || done.error != job.error
    {
        return Ok(false);
    }
    let Some(row) = registry::read_intent(&open_existing(root)?, job.kind)? else {
        return Ok(true);
    };
    // 即使历史成功也要尊重同一代的未决发布或卸载意图；其他任务的记录不能冒领本任务。
    if row.id != job.release_id || row.install_job != Some(job.id) {
        return Ok(true);
    }
    if row.state != "publishing" {
        return Ok(false);
    }
    registry::committed(db, job.kind, &row).map_err(io::Error::other)
}

fn released_at(job: &Job, file: &File) -> Option<std::time::SystemTime> {
    // publishing 的文件先于 SQLite 提交，
    // 不能把它的 mtime 借作成功结算时间。
    if job.phase == "publishing" {
        return None;
    }
    file.metadata().and_then(|meta| meta.modified()).ok()
}
