//! 批次只保存完整的编码行；行数和字节共同限制批量。

const BATCH_BYTES: usize = 256 * 1024;
const BATCH_LINES: u64 = 32;

#[derive(Default)]
pub(super) struct Batch {
    bytes: Vec<u8>,
    lines: u64,
}

impl Batch {
    pub fn pending(&self) -> u64 {
        self.lines
    }

    pub fn has_capacity(&self) -> bool {
        self.lines < BATCH_LINES && self.bytes.len() < BATCH_BYTES
    }

    pub fn push(&mut self, line: &[u8]) {
        self.bytes.extend_from_slice(line);
        self.lines += 1;
    }

    // 只借用原始缓冲，不复制数据；写者可按实际完整行数确认写入。
    pub fn records(&self) -> (&[u8], u64) {
        (&self.bytes, self.lines)
    }

    pub fn clear(&mut self) {
        // 复用缓冲容量，批次成功与否都不会再次发送同一行。
        self.bytes.clear();
        self.lines = 0;
    }
}
