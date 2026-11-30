//! 用通道同时阻塞不同业务组的首项，不依赖磁盘或机器速度判断是否并行。

use super::{LOG_WORKERS as WORKERS, run};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::{
    io,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    thread,
    time::Duration,
};

const LANES: usize = WORKERS + 1;
const WAIT: Duration = Duration::from_secs(3);

// 每组只在首项等待许可，第二项用来验证组内顺序。
struct Gate {
    entered: Sender<usize>,
    permits: Receiver<()>,
    // 统计必须发生在收到许可之前，不能把先后完成的组当作同时执行。
    active: AtomicUsize,
    peak: AtomicUsize,
}

impl Gate {
    fn hold_first(&self, index: usize) -> io::Result<bool> {
        if !index.is_multiple_of(2) {
            return Ok(true);
        }
        // 超时也扣除本次活动数，误退化成串行时测试能退出并给出错误。
        self.peak.fetch_max(self.active.fetch_add(1, Relaxed) + 1, Relaxed);
        let announced = self.entered.send(index);
        let result = announced.map_err(io::Error::other).and_then(|()| receive(&self.permits));
        self.active.fetch_sub(1, Relaxed);
        result.map(|()| true)
    }
}

// 同一个超时同时保护工人和协调方，避免错误排程使一端永远等待。
fn receive<T>(channel: &Receiver<T>) -> io::Result<T> {
    channel.recv_timeout(WAIT).map_err(io::Error::other)
}

fn unblock((arrivals, permits): (&Receiver<usize>, &Sender<()>), count: usize) -> io::Result<()> {
    // 在放行任一组之前收齐首批工人，避免靠轮转调度碰巧通过。
    for _ in 0..count {
        receive(arrivals)?;
    }
    for _ in 0..count {
        let sent = permits.send(());
        sent.map_err(io::Error::other)?;
    }
    Ok(())
}

fn collect(gate: &Gate) -> io::Result<Vec<usize>> {
    let mut receipts = Vec::new();
    let groups = (0..LANES).map(|lane| [2 * lane, 2 * lane + 1]);
    run((groups, WORKERS), &|index| gate.hold_first(index), |index, result| {
        // 只有工作者真正成功的回执才算本组已完成。
        assert!(result?);
        receipts.push(index);
        Ok(())
    })?;
    Ok(receipts)
}

fn assert_order(receipts: &[usize]) {
    assert_eq!(receipts.len(), 2 * LANES);
    for lane in 0..LANES {
        let first = receipts.iter().position(|&index| index == 2 * lane).unwrap();
        let last = receipts.iter().position(|&index| index == 2 * lane + 1).unwrap();
        // 不同组允许乱序；同一组的首项回执必须先于第二项。
        assert!(first < last);
    }
}

#[test]
fn independent_lanes_overlap_and_keep_their_order() -> io::Result<()> {
    let (entered, arrivals) = bounded(LANES);
    let (permits, released) = bounded(LANES);
    let gate = Gate { entered, permits: released, active: 0.into(), peak: 0.into() };
    let receipts = thread::scope(|scope| {
        let job = scope.spawn(|| collect(&gate));
        // 额外的一组只有在首批放行后才能继续；验证达到上限时也不会丢项。
        unblock((&arrivals, &permits), WORKERS)?;
        unblock((&arrivals, &permits), LANES - WORKERS)?;
        job.join().expect("清理测试协调线程退出")
    })?;
    assert_eq!(gate.peak.load(Relaxed), WORKERS);
    assert_order(&receipts);
    Ok(())
}
