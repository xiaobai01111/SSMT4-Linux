//! 每个工人持有一块私有缓冲；接收线程独占暂存写权和结果消费。

use super::received::ReceivedBlock;
use super::{
    Representation, RetryBudget, Run, Sink, Stop, TransferError, Unit, check_stop, range::Part, resume::Blocks, retry::RetryKey, span::Span,
};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, Scope, ScopedJoinHandle},
};

type Receipt<'a> = Result<(Span, ReceivedBlock<'a>), TransferError>;

/// 同一组工人只为一代表示服务。换代时旧线程通过本组停止信号退出。
struct WorkerPool<'a> {
    part: Part<'a>,
    blocks: Blocks,
    retry: &'a RetryBudget,
    source: usize,
    stop: &'a Stop<'a>,
}

impl<'a> WorkerPool<'a> {
    fn launch<'scope, 'env>(
        &'env self,
        scope: &'scope Scope<'scope, 'env>,
        sender: SyncSender<Receipt<'a>>,
    ) -> io::Result<ScopedJoinHandle<'scope, ()>> {
        // 线程由 scope 保证回收；独立名称便于诊断异常退出。
        thread::Builder::new().name("download-range".into()).spawn_scoped(scope, move || self.work(sender))
    }

    /// 单块网络失败结束该工人，接收者负责使其余工人同时停工。
    fn work(&self, sender: SyncSender<Receipt<'a>>) {
        while let Some(span) = self.blocks.claim() {
            if (self.stop)() {
                return;
            }
            let key = RetryKey { source: self.source, unit: Unit::Block(span.start) };
            let fetched = self.retry.block(key, self.stop, || self.part.read_block(span, self.stop));
            let receipt = fetched.map(|bytes| (span, bytes));
            let failed = receipt.is_err();
            let sent = sender.send(receipt);
            if sent.is_err() || failed {
                return;
            }
        }
    }
}

/// 启动的工人不超过正待下载的块数或调用方分配的有效连接数。
pub(super) fn ranged(assignment: (&Representation, Blocks), run: &Run<'_>, sink: &mut dyn Sink) -> Result<u64, TransferError> {
    let (representation, blocks) = assignment;
    let stopped = AtomicBool::new(false);
    let stop = || stopped.load(Ordering::Acquire) || (run.stop)();
    let pool =
        WorkerPool { part: Part { run, representation }, blocks, retry: run.retry, source: run.key(Unit::Probe).source, stop: &stop };
    // 在窄 usize 平台先用 u64 取最小值，再转换为已受限的连接数。
    let lanes = (run.lanes as u64).min(pool.blocks.missing_blocks()) as usize;
    let collector = Collector { sink, run, expected: pool.blocks.length, covered: pool.blocks.completed() };
    thread::scope(|scope| dispatch(scope, (&pool, lanes), (collector, &stopped)))
}

/// 不允许已有部分线程留活后启动顺序降级路径。
fn dispatch<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    workers: (&'env WorkerPool<'env>, usize),
    output: (Collector<'env>, &'env AtomicBool),
) -> Result<u64, TransferError> {
    let (pool, lanes) = workers;
    let (mut collector, stopped) = output;
    // 同步交接限制待写数据。每条连接至多保有自己的一个块。
    let (sender, receiver) = sync_channel(0);
    let (handles, started) = spawn(scope, (pool, lanes), sender);
    let collected = started.and_then(|()| collector.collect(&receiver));
    // 错误、取消和写入失败都会先关接收端，解除被有界通道阻塞的发送者。
    stopped.store(true, Ordering::Release);
    drop(receiver);
    // 先收尾所有句柄，再转交网络结果；异常展开也不会留下额外线程。
    join(handles)?;
    collected
}

fn spawn<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    workers: (&'env WorkerPool<'env>, usize),
    sender: SyncSender<Receipt<'env>>,
) -> (Vec<ScopedJoinHandle<'scope, ()>>, Result<(), TransferError>) {
    let (pool, lanes) = workers;
    let mut handles = Vec::with_capacity(lanes);
    // 创建部分失败时仍返回已创建的句柄，允许有序关闭和捕获 panic。
    let started = (0..lanes).try_for_each(|_| {
        let handle = pool.launch(scope, sender.clone()).map_err(TransferError::Worker)?;
        handles.push(handle);
        Ok(())
    });
    (handles, started)
}

fn join(handles: Vec<ScopedJoinHandle<'_, ()>>) -> Result<(), TransferError> {
    // 即使一个工人异常展开也必须收齐另外所有线程。
    let panics = handles.into_iter().map(|handle| handle.join().is_err()).fold(false, |seen, failure| seen | failure);
    if panics {
        return Err(TransferError::Worker(io::Error::other("分段工人异常退出")));
    }
    Ok(())
}

/// 调用者线程收齐每个整块后按偏移交付。到达顺序不影响覆盖。
struct Collector<'a> {
    sink: &'a mut dyn Sink,
    run: &'a Run<'a>,
    expected: u64,
    covered: u64,
}

impl Collector<'_> {
    fn collect(&mut self, receiver: &Receiver<Receipt<'_>>) -> Result<u64, TransferError> {
        let mut downloaded = self.covered;
        for receipt in receiver {
            check_stop(self.run.stop)?;
            let (span, bytes) = receipt?;
            // Range 校验与完整接收已结束，同一块只会交付一次。
            self.sink.write_at(span.start, &bytes.release()).map_err(TransferError::Write)?;
            // 接收者在返回前已完成文件和 日志 检查点，才允许清除持久派发。
            self.run.retry.confirm(self.run.key(Unit::Block(span.start)))?;
            downloaded += span.len();
        }
        // 所有发送者都退出且期望长度已覆盖，此时才报告分段完成。
        check_stop(self.run.stop)?;
        super::finish(Some(self.expected), downloaded)
    }
}
