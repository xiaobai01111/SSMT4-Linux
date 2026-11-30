//! 在入队前抛弃超出预算的数据；嵌套字段另有限制，避免小字符串组成巨大事件。

use crate::logging::event::{Event, MAX_LABEL_BYTES as LABEL, MAX_MESSAGE_BYTES as MESSAGE};
use serde_json::{Map, Value};

// 正文和详情分别限长；队列保留 UTF-8 而不是先分配 JSON 缓冲区。
const DETAIL: usize = 2048;
const CHAIN: usize = 8;
const TAGS: usize = 16;

// 为 JSON 转义、历史字段别名和固定封套保留空间。
pub(super) fn bound(event: &mut Event) {
    for label in [&mut event.module, &mut event.event] {
        text(label, LABEL);
    }
    text(&mut event.message, MESSAGE);
    for label in [
        &mut event.code,
        &mut event.file,
        &mut event.task_id,
        &mut event.operation_id,
        &mut event.game_id,
        &mut event.phase,
        &mut event.transfer_id,
        &mut event.channel,
        &mut event.native_level,
        &mut event.target,
        &mut event.timestamp,
        &mut event.application_id,
        &mut event.thread_name,
        &mut event.trace_id,
        &mut event.span_id,
        &mut event.parent_span_id,
        &mut event.request_id,
    ]
    .into_iter()
    .flatten()
    {
        text(label, LABEL);
    }
    // 堆栈与原文没有特权；超限时只保留固定标记。
    for detail in [&mut event.cause, &mut event.stack, &mut event.raw_message].into_iter().flatten() {
        text(detail, DETAIL);
    }
    list(&mut event.tags, TAGS, 96);
    list(&mut event.error_chain, CHAIN, 512);
    Budget::new().object(&mut event.fields, 0);
}

// 先限制元素数量，再遍历被保留的项，避免重复检查已丢弃的大量字符串。
fn list(list: &mut Vec<String>, count: usize, max: usize) {
    list.truncate(count);
    if list.capacity() > 2 * count {
        list.shrink_to_fit();
    }
    for value in list {
        text(value, max);
    }
}

fn text(value: &mut String, max: usize) {
    if value.len() > max {
        // 超限时不输出可能误导排查的半条诊断。
        value.clear();
        if max >= 11 {
            value.push_str("[TRUNCATED]");
        }
    }
    // 截断不释放容量；不能让保留一个很短字段的排队项继续占有巨大缓冲区。
    if value.capacity() > max * 2 {
        value.shrink_to_fit();
    }
}

// 嵌套字段同时限制总节点数与文本字节；只限制单值无法约束数组。
struct Budget {
    nodes: usize,
    bytes: usize,
}

impl Budget {
    fn new() -> Self {
        Self { nodes: 64, bytes: 4096 }
    }

    // 预算一旦用尽只删除多余项，不把占位内容再次加入队列。
    fn take(&mut self, bytes: usize) -> bool {
        if self.nodes == 0 || bytes > self.bytes {
            return false;
        }
        self.nodes -= 1;
        self.bytes -= bytes;
        true
    }

    // 每个对象键也消耗节点与字节预算。
    fn object(&mut self, fields: &mut Map<String, Value>, depth: u8) {
        fields.retain(|key, value| key.len() <= 96 && self.take(key.len()) && self.value(value, depth + 1));
    }

    fn value(&mut self, value: &mut Value, depth: u8) -> bool {
        if depth > 4 || !self.take(1) {
            return false;
        }
        match value {
            Value::String(content) => {
                text(content, self.bytes.min(512));
                self.bytes -= content.len();
            }
            Value::Object(fields) => self.object(fields, depth),
            Value::Array(items) => self.array(items, depth),
            _ => (),
        }
        true
    }

    fn array(&mut self, items: &mut Vec<Value>, depth: u8) {
        items.retain_mut(|item| self.value(item, depth + 1));
        // retain 不释放旧容量，保留少量项也不能占用原数组的大缓冲区。
        if items.capacity() > 2 * items.len() {
            items.shrink_to_fit();
        }
    }
}
