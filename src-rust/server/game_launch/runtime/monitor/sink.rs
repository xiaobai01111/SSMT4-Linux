//! 普通行和严重事件共享同一计数窗口。退出和计数走独立的生命周期通道。
use super::*;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Default)]
pub(super) struct Sink {
    pub(super) records: u64,
    pub(super) discarded: u64,
    pub(super) incomplete: bool,
    pub(super) umu_import_failed: bool,
    #[cfg(test)]
    pub(super) events: Vec<Value>,
    // 协议写端断开后停止新的普通行投递。
    lost: bool,
    window: Option<Instant>,
    accepted: usize,
    priority: usize,
}

// 通用严重等级保留固定额度，其他特定故障标记取自活动资源。
fn priority(line: &str) -> bool {
    static LEVEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\berr(?:or)?\b|\bfatal\b").unwrap());
    LEVEL.is_match(line) || lines::log_policy().is_ok_and(|rules| rules.evidence.priority(line))
}

impl Sink {
    // 源文件发生不确定的缺口时，不猜测到底丢了多少行。
    pub(super) fn gap(&mut self) {
        self.incomplete = true;
    }
    pub(super) fn drop_line(&mut self) {
        self.discarded += 1;
    }

    pub(super) fn ready(&mut self, line: &str) -> bool {
        // ||发送失败的记录和主动限流的记录都需要计入丢弃数。
        if self.lost {
            return false;
        }
        // 单调时钟限定每秒解析预算，不受系统校时影响。
        if self.window.is_none_or(|start| start.elapsed() >= Duration::from_secs(1)) {
            self.window = Some(Instant::now());
            self.accepted = 0;
            self.priority = 0;
        }
        if self.accepted < 2240 {
            self.accepted += 1;
            return true;
        }
        // 预留严重错误额度，避免高频调试日志挤掉全部异常证据。
        if self.priority >= 160 || !priority(line) {
            return false;
        }
        self.priority += 1;
        true
    }

    pub(super) fn record(&mut self, event: Value) {
        // 终态只保留证据标记，不把 Wine 行复制进故障原因。
        self.umu_import_failed |= lines::log_policy().is_ok_and(|rules| rules.evidence.loader_failed(&event));
        #[cfg(test)]
        self.events.push(event);
        #[cfg(not(test))]
        if self.lost || !frame(&json!({"kind":"record","event":event})) {
            self.lost = true;
            self.gap();
            self.drop_line();
            return;
        }
        self.records += 1;
    }

    pub(super) fn sample(&mut self, pid: u32) {
        if !self.ready("") {
            return;
        }
        // 只读取被监督进程的数值字段，不传递整个 procfs 状态文件。
        match std::fs::read_to_string(format!("/proc/{pid}/status")) {
            Ok(text) => self.process_status(&text, pid),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => self.gap(),
        }
    }

    // 不假设 procfs 字段顺序；缺少 RSS 时仍能报告线程数。
    fn process_status(&mut self, text: &str, pid: u32) {
        let number = |key: &str| text.lines().find_map(|line| line.strip_prefix(key))?.split_whitespace().next()?.parse::<u64>().ok();
        let Some(threads) = number("Threads:") else { return };
        let mut fields = json!({"threads":threads});
        if let Some(rss) = number("VmRSS:") {
            fields["residentKiB"] = json!(rss);
        }
        self.record(json!({"module":"application.resource","event":"process_sample","level":"DEBUG",
            "processId":pid,"message":"游戏命令资源采样","fields":fields}));
    }
}
