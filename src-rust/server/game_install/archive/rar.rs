//! RAR5 的每卷都是独立容器。先检查卷号和结束标志，避免解码器把缺尾卷解释为正常 EOF。

use super::{
    LIMIT, Volume, invalid,
    rar_header::{extensions, file_fields, vint},
};
use flate2::Crc;
use std::{io, os::unix::fs::FileExt};

// 包头 CRC 覆盖长度字段本身；其编码不一定是最短编码，必须使用原字节核对。
fn header_size(prefix: &[u8]) -> io::Result<(usize, usize)> {
    let mut bytes = prefix;
    let size = vint(&mut bytes)?;
    if size > 0x1fffff {
        return Err(invalid("RAR5 卷头过大"));
    }
    let encoded = prefix.len() - bytes.len();
    Ok((encoded, size as usize))
}

// 不搜索可执行 SFX 头，不把任意程序内恰好出现的签名当成游戏卷。
fn signature(volume: &Volume) -> io::Result<()> {
    let mut signature = [0; 8];
    volume.file.read_exact_at(&mut signature, 0)?;
    if signature != *b"Rar!\x1a\x07\x01\0" {
        return Err(invalid("不是原生 RAR5 卷"));
    }
    Ok(())
}

// next 是卷内物理位置，与跨卷的解码偏移无关。
struct Block {
    kind: u64,
    next: u64,
    flags: u64,
    number: u64,
    continuation: bool,
}

fn optional(fields: &mut &[u8], present: bool) -> io::Result<u64> {
    if present { vint(fields) } else { Ok(0) }
}

impl Block {
    fn fields(mut fields: &[u8], body_at: u64, length: u64) -> io::Result<Self> {
        let kind = vint(&mut fields)?;
        let common = vint(&mut fields)?;
        // 公共标志决定这两个可变字段是否存在，不能无条件读取。
        let extra = optional(&mut fields, common & 1 != 0)?;
        let data = optional(&mut fields, common & 2 != 0)?;
        let next = body_at.checked_add(data).filter(|&n| n <= length).ok_or_else(|| invalid("RAR5 数据区被截断"))?;
        if matches!(kind, 2 | 3) {
            validate_fields(kind, fields, extra)?;
        }
        let flags = optional(&mut fields, matches!(kind, 1 | 5))?;
        // 只有主头声明了卷号字段，结束头的同一位不表示读取额外编号。
        let number = optional(&mut fields, kind == 1 && flags & 2 != 0)?;
        Ok(Self { kind, next, flags, number, continuation: common & 8 != 0 })
    }

    fn at(volume: &Volume, pos: u64, buffer: &mut Vec<u8>) -> io::Result<Self> {
        // 长度字段最多三个字节，只按不超过 2 MiB 的规范上限分配可复用的元数据缓冲。
        let mut prefix = [0; 7];
        volume.file.read_exact_at(&mut prefix, pos)?;
        let (encoded, size) = header_size(&prefix[4..])?;
        let body_at =
            pos.checked_add((4 + encoded + size) as u64).filter(|&n| n <= volume.length).ok_or_else(|| invalid("RAR5 包头越界"))?;
        buffer.resize(encoded + size, 0);
        volume.file.read_exact_at(buffer, pos + 4)?;
        // 在信任大小、跳转位置与扩展标志前校验整段元数据；正文仍交给解码器流式读取。
        let mut crc = Crc::new();
        crc.update(buffer);
        if crc.sum().to_le_bytes() != prefix[..4] {
            return Err(invalid("RAR5 包头 CRC 不符"));
        }
        Self::fields(&buffer[encoded..], body_at, volume.length)
    }

    fn count(&self, entries: usize) -> io::Result<usize> {
        // 首个片段才增加一次逻辑条目；续卷和服务头都不计为另一个游戏文件。
        if !matches!(self.kind, 2 | 3) {
            return Err(invalid("不支持的 RAR5 块类型"));
        }
        let count = entries + usize::from(self.kind == 2 && !self.continuation);
        if count > LIMIT {
            return Err(invalid("RAR5 卷内条目超限"));
        }
        Ok(count)
    }

    fn end(&self, volume: &Volume, more: bool) -> io::Result<()> {
        // 结束标志必须与调用方提供的清单尾部位置双向一致。
        if (self.flags & 1 != 0) != more {
            return Err(invalid("RAR5 缺少下一卷或清单含多余卷"));
        }
        padding(volume, self.next)
    }

    fn first(&self, index: usize, count: usize) -> io::Result<()> {
        if self.kind == 4 {
            return Err(invalid("不支持加密 RAR5"));
        }
        if self.kind != 1 {
            return Err(invalid("RAR5 主头缺失"));
        }
        // 首卷可能没有卷号字段（隐含 0），后续卷必须与清单序号吻合。
        if self.number != index as u64 || count > 1 && self.flags & 1 == 0 {
            return Err(invalid(format!("RAR5 卷序不符：清单第 {} 卷，卷头编号 {}", index + 1, self.number)));
        }
        Ok(())
    }
}

fn validate_fields(kind: u64, fields: &[u8], extra: u64) -> io::Result<()> {
    // 扩展区位于头末，文件字段的解析器不得吞掉其中的记录。
    let start = fields.len().checked_sub(usize::try_from(extra).map_err(invalid)?).ok_or_else(|| invalid("RAR5 扩展区越界"))?;
    let (main, records) = fields.split_at(start);
    file_fields(kind, main)?;
    extensions(records)
}

fn padding(volume: &Volume, mut offset: u64) -> io::Result<()> {
    // 写卷工具会在非尾卷的结束标志后填零补齐，不允许附加另一个容器。
    let mut buffer = [0; 4096];
    while offset < volume.length {
        let n = (volume.length - offset).min(buffer.len() as u64) as usize;
        volume.file.read_exact_at(&mut buffer[..n], offset)?;
        let nonzero = buffer[..n].iter().any(|&b| b != 0);
        if nonzero {
            return Err(invalid("RAR5 卷尾包含额外数据"));
        }
        offset += n as u64;
    }
    Ok(())
}

pub(super) fn validate(volume: &Volume, index: usize, count: usize) -> io::Result<usize> {
    signature(volume)?;
    // 每卷各自携带主头，不能把后卷直接当成上一卷正文继续扫描。
    let mut buffer = Vec::new();
    let main = Block::at(volume, 8, &mut buffer)?;
    main.first(index, count)?;
    let mut pos = main.next;
    let mut entries = 0;
    // 所有卷都必须包含明确的结束块：数据区后恰好 EOF 不代表集合完整。
    loop {
        let block = Block::at(volume, pos, &mut buffer)?;
        pos = block.next;
        if block.kind == 5 {
            block.end(volume, index + 1 < count)?;
            // 调用方还会对按卷累加后的逻辑条目总数限制上界。
            return Ok(entries);
        }
        entries = block.count(entries)?;
    }
}
