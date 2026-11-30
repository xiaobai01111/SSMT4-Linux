//! 四个生产者走真实有界入口，临时目录提供独立文件写者。

use super::{HIGH, NORMAL, test_support::WAIT};
use crate::logging::{Event, Level, Logger, Policy, sinks::Location};
use std::{
    fs, io, thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const PRODUCERS: usize = 4;
const ATTEMPTS: usize = 3000;

// 只在显式执行时采样，单元测试默认不产生负载或性能日志。
#[test]
#[ignore = "性能基准：显式使用 --ignored --nocapture"]
fn benchmark_logging_pipeline() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let session = (Uuid::new_v4().to_string(), Policy::default());
    let directory = File::open(root.path())?;
    let logger = Logger::with_output(session, (Location::Directory(directory), io::sink()));
    // 基线 RSS 包含已打开的后台消费者，但不包含负载采样缓冲。
    let before = rss()?;
    let started = Instant::now();
    let latencies = load(&logger)?;
    let producing = started.elapsed();
    // 吞吐分开报告生产者结束与全部输出冲刷完成的时间。
    logger.flush(WAIT)?;
    let stats = logger.stats();
    let elapsed = started.elapsed();
    report(&latencies, (producing, elapsed), (&stats, before, rss()?));
    assert!(stats["backlogPeak"].as_u64().expect("应报告峰值") <= (HIGH + NORMAL) as u64);
    Ok(())
}

use fs::File;

fn load(logger: &Logger) -> io::Result<Vec<u128>> {
    let mut samples = thread::scope(|scope| {
        // 线程退出前汇总全部调用延迟，计入被拒收的尝试。
        let workers = (0..PRODUCERS).map(|worker| scope.spawn(move || produce(logger, worker))).collect::<Vec<_>>();
        join_samples(workers)
    })?;
    // 排序只有一份副本，RSS 报告包含这些真实采样缓冲。
    samples.sort_unstable();
    Ok(samples)
}

// 记录任一生产线程的失败，不能把采样数据不足当成更快的性能。
fn join_samples(workers: Vec<thread::ScopedJoinHandle<'_, io::Result<Vec<u128>>>>) -> io::Result<Vec<u128>> {
    let mut all = Vec::with_capacity(PRODUCERS * ATTEMPTS);
    for worker in workers {
        let values = worker.join().map_err(|_| io::Error::other("基准生产者退出"))??;
        all.extend(values);
    }
    Ok(all)
}

fn produce(logger: &Logger, worker: usize) -> io::Result<Vec<u128>> {
    let mut values = Vec::with_capacity(ATTEMPTS);
    for index in 0..ATTEMPTS {
        let start = Instant::now();
        let level = if index.is_multiple_of(64) { Level::Error } else { Level::Info };
        let event = Event::new(level, ("download", "benchmark"), &format!("基准事件 {worker}-{index}"));
        let result = logger.rust(event);
        admissible(result)?;
        values.push(start.elapsed().as_nanos());
    }
    Ok(values)
}

// 有界队列满时的拒绝也计入延迟；真实入口错误仍中止基准。
fn admissible(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
        other => other,
    }
}

type Resident = (u64, u64);

// 合并后按纳秒排序计算分位数，队列高水位单独从分发器读取。
fn report(
    latencies: &[u128],
    (producing, elapsed): (Duration, Duration),
    (stats, before, after): (&serde_json::Value, Resident, Resident),
) {
    let percentile = |numerator| latencies[(latencies.len() - 1) * numerator / 100];
    let processed = stats["processed"].as_f64().expect("应报告已处理记录");
    eprintln!(
        "attempts/s={:.0} processed/s={:.0} p50/p95/p99_ns={}/{}/{} backlog_peak={} dropped={} file_dropped={} console_dropped={} rss_kib_before/after={} / {} rss_peak_kib={}",
        latencies.len() as f64 / producing.as_secs_f64(),
        processed / elapsed.as_secs_f64(),
        percentile(50),
        percentile(95),
        percentile(99),
        stats["backlogPeak"],
        stats["dropped"],
        stats["fileDropped"],
        stats["consoleDropped"],
        before.0,
        after.0,
        after.1
    );
}

fn rss() -> io::Result<Resident> {
    // Linux 进程自己的快照，无外部进程或测试机全局采样依赖。
    let info = fs::read_to_string("/proc/self/status")?;
    Ok((status(&info, "VmRSS:")?, status(&info, "VmHWM:")?))
}

fn status(info: &str, key: &str) -> io::Result<u64> {
    let field = info.lines().find_map(|line| line.strip_prefix(key)).and_then(|field| field.split_whitespace().next());
    let value = field.ok_or_else(|| io::Error::other("/proc 缺少内存统计"))?;
    value.parse::<u64>().map_err(io::Error::other)
}
