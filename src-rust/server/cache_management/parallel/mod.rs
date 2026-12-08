//! 手动批次只并发互不争用业务锁的候选。回执仍由协调线程按完成顺序追加。

use super::{Source, clean::Batch, release::Journal, snapshot::Snapshot};
use crate::server::{
    download::{DownloadManager, cache_transfer_shard},
    game_install::service::Service,
};
use std::{
    collections::BTreeMap,
    io,
    sync::{Mutex, mpsc},
    thread,
    time::Duration,
};

// 下载并行会重复读取业务账本，保留原上限；独立日志卷在同步磁盘时可用更多工人。
const DOWNLOAD_WORKERS: usize = 4;
const LOG_WORKERS: usize = 16;
type Outcome = (usize, io::Result<bool>);
pub(super) type Report<'a> = dyn FnMut(usize, io::Result<bool>) -> io::Result<()> + 'a;

type Services<'a> = (&'a DownloadManager, &'a Service);

pub(super) fn manual(
    batch: &Batch,
    (services, period): (Services<'_>, Duration),
    report: impl FnMut(usize, io::Result<bool>) -> io::Result<()>,
) -> io::Result<()> {
    // 空批和单项继续走叶级事务，不为它们创建共享租约或工作线程。
    let (snapshot, indices) = (&batch.snapshot, &batch.indices);
    let action = |index: usize, lease| batch.release(&snapshot.items[index], services, (period, lease));
    if indices.len() < 2 {
        return serial(indices.iter().copied(), |index| action(index, None), report);
    }
    many(batch, (services, period), report)
}

fn many(
    batch: &Batch,
    context: (Services<'_>, Duration),
    mut report: impl FnMut(usize, io::Result<bool>) -> io::Result<()>,
) -> io::Result<()> {
    if batch.indices.iter().any(|&i| batch.snapshot.items[i].group().0 != Some(Source::Logs)) {
        crate::server::filesystem::UserDirs::current()?.open_data_dir()?;
    }
    // 只建立一次目录租约，外部重放须等所有在途事务结束。
    let journal = Journal::writer()?;
    let category = |index: usize| lane(&batch.snapshot, index);
    // 游戏锁内可能再次持有下载分片；不同来源的排程段不能重叠。
    batch
        .indices
        .chunk_by(|&a, &b| category(a) == category(b))
        .try_for_each(|indices| run_slice((batch, indices), (context, &journal), &mut report))
}

fn run_slice(
    (batch, indices): (&Batch, &[usize]),
    ((services, period), journal): ((Services<'_>, Duration), &Journal),
    report: &mut Report<'_>,
) -> io::Result<()> {
    let snapshot = &batch.snapshot;
    let release = |index: usize| batch.release(&snapshot.items[index], services, (period, Some(journal)));
    // 每段只依赖自身的锁和日志租约；其他来源仍按快照序逐项推进。
    match lane(snapshot, indices[0]).0 {
        Some(Source::Download) => run((downloads(snapshot, indices), DOWNLOAD_WORKERS), &release, report),
        Some(Source::Logs) => run((indices.iter().map(|&index| [index]), LOG_WORKERS), &release, report),
        Some(Source::GameInstall) => batch.release_game((indices, journal), (services, period), report),
        _ => serial(indices.iter().copied(), release, report),
    }
}

fn serial(
    mut indices: impl Iterator<Item = usize>,
    release: impl Fn(usize) -> io::Result<bool>,
    mut report: impl FnMut(usize, io::Result<bool>) -> io::Result<()>,
) -> io::Result<()> {
    indices.try_for_each(|index| report(index, release(index)))
}

fn lane(snapshot: &Snapshot, index: usize) -> (Option<Source>, Option<i64>) {
    let item = &snapshot.items[index];
    match item.group() {
        (source @ Some(Source::GameInstall), task @ Some(_)) if item.claims.len() == 1 => (source, task),
        (source @ Some(Source::Download), Some(_)) | (source @ Some(Source::Logs), _) => (source, None),
        // 多业务凭据不能被某一个任务的批量授权覆盖。
        _ => (None, None),
    }
}

fn downloads(snapshot: &Snapshot, indices: &[usize]) -> impl ExactSizeIterator<Item = Vec<usize>> {
    let mut shards = BTreeMap::<_, Vec<_>>::new();
    // 按实际锁的分片而非任务号归组；组内保留正文、分块、布局的原有顺序。
    for &index in indices {
        let task = snapshot.items[index].group().1.expect("下载项有任务号");
        shards.entry(cache_transfer_shard(task)).or_default().push(index);
    }
    shards.into_values()
}

fn run<J: IntoIterator<Item = usize> + Send>(
    (jobs, limit): (impl ExactSizeIterator<Item = J> + Send, usize),
    release: &(impl Fn(usize) -> io::Result<bool> + Sync),
    mut report: impl FnMut(usize, io::Result<bool>) -> io::Result<()>,
) -> io::Result<()> {
    let count = jobs.len().min(limit);
    if count < 2 {
        return serial(jobs.flatten(), release, report);
    }
    let queue = Mutex::new(jobs);
    thread::scope(|scope| launch((scope, count), &queue, release)?.into_iter().try_for_each(|(index, outcome)| report(index, outcome)))
}

fn launch<'scope, J: IntoIterator<Item = usize> + Send>(
    (scope, count): (&'scope thread::Scope<'scope, '_>, usize),
    queue: &'scope Mutex<impl Iterator<Item = J> + Send>,
    release: &'scope (impl Fn(usize) -> io::Result<bool> + Sync),
) -> io::Result<mpsc::Receiver<Outcome>> {
    // 回执缓冲只覆盖在途工人；接收结束并等待所有工人退出之后才允许重扫。
    let (sender, receiver) = mpsc::sync_channel(count);
    for _ in 0..count {
        let sender = sender.clone();
        thread::Builder::new().spawn_scoped(scope, move || work(queue, release, sender))?;
    }
    // 协调方不保留写端；最后一个工人退出即可结束回执流。
    Ok(receiver)
}

fn work<J: IntoIterator<Item = usize>>(
    queue: &Mutex<impl Iterator<Item = J>>,
    release: &impl Fn(usize) -> io::Result<bool>,
    sender: mpsc::SyncSender<Outcome>,
) -> Result<(), mpsc::SendError<Outcome>> {
    // 不在取下一组的短锁内复核和删除文件。
    let next = || queue.lock().expect("清理队列锁").next();
    // 接收端已中止时立即停止领取项目，不尝试补发没有接收者的回执。
    let deliver = |index| sender.send((index, release(index)));
    std::iter::from_fn(next).flatten().try_for_each(deliver)
}

#[cfg(test)]
mod tests;
