//! 每个输出独占有界通道和线程；令牌用于限时等待，不阻塞生产者。

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread,
};

// 两个子模块共享队列协议，各自只处理对应的输入设备。
mod disk;
mod stream;
pub(super) use disk::file;
pub(super) use stream::console;

const CHUNKS: usize = 128;
// 单条记录在编码器另有限长；通道不会间接保留无界字节。
pub(super) type Reply = Sender<io::Result<()>>;

// 测试可注入独立目录；生产持久化只写固定日志根。
pub(super) enum Location {
    User(super::StoragePolicy),
    None,
    #[cfg(test)]
    Directory(std::fs::File),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    File,
    Console,
}

// 故障走独立短队列而非日志门面，避免失败设备递归报告。
pub(super) struct Notice {
    pub kind: Kind,
    pub code: &'static str,
    pub message: &'static str,
    pub error: io::Error,
    pub queued_at: std::time::Instant,
}

pub(super) enum Work {
    Line(Arc<Vec<u8>>),
    Flush(Reply),
    Close(Reply),
}

// 快照跨线程读取；计数不用于事件之间的同步或排序。
#[derive(Default)]
pub(super) struct Counts {
    pub written: AtomicU64,
    pub errors: AtomicU64,
    pub dropped: AtomicU64,
}

pub(super) struct Sink {
    tx: Sender<Work>,
    pub counts: Arc<Counts>,
    pub done: Receiver<()>,
}

impl Sink {
    pub fn line(&self, bytes: Arc<Vec<u8>>, priority: bool) {
        // 普通事件只可使用四分之三，严重事件和控制屏障有尾部空间。
        if !priority && self.tx.len() >= CHUNKS * 3 / 4 {
            self.counts.dropped.fetch_add(1, Relaxed);
            return;
        }
        self.enqueue(Work::Line(bytes));
    }

    pub fn enqueue(&self, work: Work) {
        let Err(error) = self.tx.try_send(work) else {
            return;
        };
        let refused = match error {
            TrySendError::Full(work) | TrySendError::Disconnected(work) => work,
        };
        self.refused(refused);
    }

    fn refused(&self, work: Work) {
        // 控制消息没有丢弃额度，调用者必须收到未被设备接收的失败。
        match work {
            Work::Flush(reply) | Work::Close(reply) => acknowledge(reply, Err(io::Error::other("日志输出队列不可用"))),
            _ => {
                self.counts.dropped.fetch_add(1, Relaxed);
            }
        }
    }
}

fn spawn(name: &str, run: impl FnOnce(&Receiver<Work>, &Counts) + Send + 'static) -> (Sink, io::Result<()>) {
    let (tx, rx) = bounded(CHUNKS);
    let (finished, done) = bounded::<()>(1);
    let counts = Arc::new(Counts::default());
    let owned = Arc::clone(&counts);
    let started = thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&rx, &owned)));
            // 线程异常退出统计丢下的待处理消息，不重启或反复打开设备。
            if result.is_err() {
                owned.errors.fetch_add(1, Relaxed);
                owned.dropped.fetch_add(rx.len() as u64, Relaxed);
            }
            drop(finished); // 通知宿主该消费者不再处理 I/O。
        })
        .map(drop);
    (Sink { tx, counts, done }, started)
}

fn acknowledge(reply: Reply, result: io::Result<()>) {
    // 发起方可在设备完成前超时，回执断开不是新的设备故障。
    match reply.try_send(result) {
        Ok(()) | Err(_) => {}
    }
}

// 通知队列被压满时也可从设备计数观察故障，不能阻塞其他设备。
fn publish(notices: &Sender<Notice>, counts: &Counts, notice: Notice) {
    if notices.try_send(notice).is_err() {
        counts.dropped.fetch_add(1, Relaxed);
    }
}
