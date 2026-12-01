//! 多个工人独立重组文件，只有创建目标路径时共享同一棵已认领的目录树。
use super::{Checkpoints, ChunkFile, DCtx, Scratch, Stamp, Verified, WrittenFiles, assemble, invalid};
use crate::server::game_install::{archive::tree::Tree, progress::Meter};
use std::{
    fs::File,
    io,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

type Completed<'a> = (&'a str, (Stamp, [u8; 32]));
struct Pool<'a> {
    tree: Mutex<Tree<'a>>,
    next: AtomicUsize,
    bytes: AtomicU64,
    stopped: AtomicBool,
}

impl Pool<'_> {
    fn run<'a>(&self, source: (&Verified, &[&'a ChunkFile]), sender: mpsc::Sender<io::Result<Completed<'a>>>, context: DCtx<'static>) {
        let (verified, files) = source;
        // 每个工人只占用一个解码窗口，无需缓存整个文件；同文件的块顺序仍由清单决定。
        let mut scratch = Scratch { context, buffer: [0; 64 * 1024], stop: &|| false };
        while !self.stopped.load(Ordering::Relaxed) {
            // fetch_add 只分配下标；文件正文和已校验介质始终由引用而非该计数器保护。
            let Some(file) = files.get(self.next.fetch_add(1, Ordering::Relaxed)) else {
                break;
            };
            let result = self.member((verified, file), &mut scratch);
            // 失败的成员仍须通知汇总者；停止标志只阻止继续分配其他文件。
            if result.is_err() {
                self.stopped.store(true, Ordering::Relaxed);
            }
            // 接收者已经退场时，丢弃本地描述符并终止派工。
            let delivered = sender.send(result);
            if delivered.is_err() {
                return;
            }
        }
    }

    fn member<'a>(&self, source: (&Verified, &'a ChunkFile), scratch: &mut Scratch<'_>) -> io::Result<Completed<'a>> {
        let name = source.1.path.as_str();
        // 叶文件错误关联单个成员路径，避免只收到无法定位的解码器错误。
        self.destination(name)
            .and_then(|output| assemble(source, output, (scratch, &self.bytes)))
            .map(|proof| (name, proof))
            .map_err(|e| io::Error::new(e.kind(), format!("重组游戏文件 {name}：{e}")))
    }

    // 归档树在锁内独占创建叶文件；写正文和计算摘要时只持有该工人的文件描述符。
    fn destination(&self, path: &str) -> io::Result<File> {
        self.tree.lock().map_err(|_| invalid("重组目录锁异常"))?.destination(path, false)?.ok_or_else(|| invalid("缺少重组目标"))
    }

    fn collect<'a>(
        &self,
        receiver: mpsc::Receiver<io::Result<Completed<'a>>>,
        (meter, checkpoints): (&mut Meter<'_>, &mut Checkpoints<'_, 'a>),
        mut written: WrittenFiles<'a>,
    ) -> io::Result<WrittenFiles<'a>> {
        let mut last = 0;
        // 单线程汇总是检查点的唯一发布方，工人交回结果时正文已经同步。
        loop {
            let count = match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(result) => {
                    let (name, proof) = result?;
                    checkpoints.record(name, proof)?;
                    written.insert(name, proof);
                    1
                }
                Err(mpsc::RecvTimeoutError::Timeout) => 0,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            // 超时也转发写入量，一个大文件尚未完成时界面仍有进展。
            let current = self.bytes.load(Ordering::Relaxed);
            meter.wrote(current - last);
            meter.add(count, current - last);
            last = current;
        }
        checkpoints.flush()?;
        // 成功退出前清空最后一批记录，再发布最终进度。
        meter.flush();
        Ok(written)
    }
}

pub(in crate::server::game_install) struct Target<'a> {
    pub dir: &'a File,
    pub job: i64,
    pub plan_sha: &'a str,
    pub resume: bool,
}

pub(in crate::server::game_install) fn expand<'a>(
    (verified, files): (&Verified, &'a [ChunkFile]),
    (target, meter): (Target<'_>, &mut Meter<'_>),
    check_space: impl FnOnce(u64) -> io::Result<()>,
) -> io::Result<WrittenFiles<'a>> {
    // 候选目录身份在启动工人前一次绑定，所有检查点共用同一个数据库连接。
    let tree = Tree::for_blocks(target.dir, target.resume)?;
    let mut checkpoints = Checkpoints::bind((target.job, target.plan_sha), target.dir)?;
    let saved = checkpoints.load(files)?;
    if target.resume {
        super::recover::reconcile(target.dir, files, &saved)?;
    }
    let pending: Vec<_> = files.iter().filter(|f| !saved.contains_key(f.path.as_str())).collect();
    let remaining = pending.iter().map(|f| f.size).sum();
    // 已核验的旧文件继续占用现有空间，只为本轮重组预留剩余空间。
    check_space(remaining)?;
    // 只把持久凭据与磁盘身份一致的文件计入恢复起点。
    meter.add(saved.len() as u64, files.iter().map(|f| f.size).sum::<u64>() - remaining);
    meter.flush();
    let pool = Pool { tree: Mutex::new(tree), next: 0.into(), bytes: 0.into(), stopped: false.into() };
    pool.process((verified, &pending), (meter, &mut checkpoints), saved)
}

impl Pool<'_> {
    fn process<'a>(
        &self,
        (verified, files): (&Verified, &[&'a ChunkFile]),
        telemetry: (&mut Meter<'_>, &mut Checkpoints<'_, 'a>),
        saved: WrittenFiles<'a>,
    ) -> io::Result<WrittenFiles<'a>> {
        // 小清单和 CPU 配额较低的环境只创建实际需要的工人。
        let limit = thread::available_parallelism().map_or(1, usize::from).min(4).min(files.len());
        // 接收端结束后 scope 等待全部写者退出，出错时不会一边清理一边写入。
        thread::scope(|scope| {
            let (sender, receiver) = mpsc::channel();
            for _ in 0..limit {
                // 分配失败走普通错误路径，避免子线程 panic 使作用域崩溃。
                let context = DCtx::try_create().ok_or_else(|| invalid("无法分配重组解码窗口"))?;
                let worker = self;
                let sender = sender.clone();
                thread::Builder::new().spawn_scoped(scope, move || worker.run((verified, files), sender, context))?;
            }
            // 管道结束代表所有工人都已退出写端；调度方不能持有额外发送者。
            drop(sender);
            self.collect(receiver, telemetry, saved)
        })
    }
}
