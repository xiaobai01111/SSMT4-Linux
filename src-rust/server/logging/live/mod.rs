//! 内存环按记录数和编码字节双重限额；分页只借用有界快照。

use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, RwLock},
    time::Instant,
};

// 分页上限比环小，避免把消费端的单个 IPC 回包变为大对象。
const RECORDS: usize = 1024;
const RING_BYTES: usize = 8 * 1024 * 1024;
const PAGE_RECORDS: usize = 100;
const PAGE_BYTES: usize = 512 * 1024;

#[derive(Default)]
pub(super) struct Ring {
    bytes: usize,
    cursor: u64,
    evicted: u64,
    opening: Option<(Instant, u64)>,
    events: VecDeque<(Arc<Vec<u8>>, u64)>,
}

// 唯一分发器写入，消费者只持有快照引用。
impl Ring {
    pub fn start(&mut self) -> u64 {
        // 单调接收时钟也挡住尚未分发的旧事件；打开窗口不触发聚合或磁盘刷新。
        self.opening = Some((Instant::now(), self.cursor));
        self.cursor
    }

    pub fn stop(&mut self) {
        self.opening = None;
        self.events.clear();
        self.bytes = 0;
    }

    pub fn add(&mut self, line: Arc<Vec<u8>>, queued_at: Instant) {
        if !self.includes(queued_at) {
            return;
        }
        self.trim_to(RECORDS - 1, RING_BYTES - line.len());
        self.bytes += line.len();
        self.cursor += 1;
        self.events.push_back((line, self.cursor));
    }

    // 重复项跨越开窗边界时分开发布，窗口不能显示旧事件的次数。
    pub fn same_window(&self, first: Instant, next: Instant) -> bool {
        self.includes(first) == self.includes(next)
    }

    fn includes(&self, queued_at: Instant) -> bool {
        self.opening.is_some_and(|(at, _)| queued_at > at)
    }

    fn trim_to(&mut self, rows: usize, bytes: usize) {
        // 在新记录入环前先归还席位，以免在满额时无谓扩容。
        while self.events.len() > rows || self.bytes > bytes {
            let Some((old, cursor)) = self.events.pop_front() else {
                break;
            };
            self.bytes -= old.len();
            self.evicted = self.evicted.max(cursor);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    fn snapshot(&self, after: u64) -> (Vec<Arc<Vec<u8>>>, u64, u64) {
        // 已关闭的窗口不能继续读取旧游标。
        let Some((_, opening)) = self.opening else {
            return (Vec::new(), after, 0);
        };
        let after = after.max(opening);
        let first = after.max(self.evicted);
        let mut next = first;
        let mut bytes = 0;
        let mut rows = Vec::new();
        let visible = self.events.iter().filter(|(_, cursor)| *cursor > first);
        for (row, cursor) in visible.take(PAGE_RECORDS) {
            if bytes + row.len() * 2 > PAGE_BYTES {
                break;
            }
            rows.push(Arc::clone(row));
            next = *cursor;
            // 为 IPC 中双引号及反斜杠转义预留空间。
            bytes += row.len() * 2;
        }
        (rows, next, first - after)
    }
}

pub(super) fn page(ring: &RwLock<Ring>, after: u64) -> io::Result<Value> {
    // 只复制本页引用；序列化不占用环的锁。
    let (rows, next, skipped) = ring.read().unwrap_or_else(|error| error.into_inner()).snapshot(after);
    let events: Vec<_> = rows.iter().map(|row| std::str::from_utf8(row).expect("同一写者编码 UTF-8 文本").trim_end_matches('\n')).collect();
    Ok(json!({ "next": next, "skipped": skipped, "events": events }))
}
