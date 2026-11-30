//! seekable ZIP 只接受一块逻辑磁盘。先限制中央目录规模，并检查解码器可能规范化的原始文件名。

use super::{LIMIT, invalid, parts::Parts};
use std::io::{self, BufReader, Read, Seek, SeekFrom};

// 数值切片取自已完整读取的定长头，不能直接把未对齐内存转为结构体。
fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}

fn disk_error() -> io::Error {
    invalid("不支持原生多磁盘 ZIP（.z01/.zip），只支持普通 ZIP 的字节分片")
}

struct Directory {
    offset: u64,
    size: u64,
    count: u64,
    // 指向第一条结束记录；目录大小不包含 ZIP64 定位器或 EOCD。
    end: u64,
}

impl Directory {
    fn regular(end: &[u8], boundary: u64) -> io::Result<Self> {
        // 有 ZIP64 定位器时也要核对普通头的磁盘字段。
        if le16(&end[4..]) != 0 || le16(&end[6..]) != 0 || le16(&end[8..]) != le16(&end[10..]) {
            return Err(disk_error());
        }
        Ok(Self { offset: le32(&end[16..]) as u64, size: le32(&end[12..]) as u64, count: le16(&end[10..]) as u64, end: boundary })
    }

    fn large(record: &[u8], pos: u64) -> io::Result<Self> {
        // 当前磁盘和目录起始磁盘必须都是零，并且本盘记录数就是全部记录数。
        if le32(&record[16..]) != 0 || le32(&record[20..]) != 0 || le64(&record[24..]) != le64(&record[32..]) {
            return Err(disk_error());
        }
        Ok(Self { offset: le64(&record[48..]), size: le64(&record[40..]), count: le64(&record[32..]), end: pos })
    }

    // 在将计数转为 usize 之前拒绝过量记录，中央目录也不得越过结束记录。
    fn bounds(&self) -> io::Result<(u64, u64, usize)> {
        if self.count > LIMIT as u64 || self.offset.checked_add(self.size) != Some(self.end) {
            return Err(invalid("ZIP 中央目录边界或条目计数异常"));
        }
        Ok((self.offset, self.end, self.count as usize))
    }
}

// ZIP64 定位器紧邻普通结束记录，不在文件任意位置搜索相似字节。
fn extended(reader: &Parts<'_>, locator: &[u8], boundary: u64) -> io::Result<Directory> {
    if le32(&locator[4..]) != 0 || le32(&locator[16..]) != 1 {
        return Err(disk_error());
    }
    let pos = le64(&locator[8..]);
    let mut record = [0; 56];
    reader.at(pos, &mut record)?;
    let size = le64(&record[4..]);
    // 长度从定长 12 字节前缀之后计算，容许可选数据但不能留下未解释的间隙。
    let end = pos.checked_add(12).and_then(|n| n.checked_add(size));
    if !record.starts_with(b"PK\x06\x06") || size < 44 || end != Some(boundary - 20) {
        return Err(invalid("ZIP64 结束记录不完整"));
    }
    Directory::large(&record, pos)
}

// 注释中也可能出现签名，只接受其声明长度恰好落到物理尾部的 EOCD。
fn directory(reader: &Parts<'_>) -> io::Result<(u64, u64, usize)> {
    // EOCD 注释长度只有 16 位；只读固定头和最长注释覆盖的末尾区间。
    let mut tail = vec![0; reader.length.min(22 + 65535) as usize];
    let start = reader.length - tail.len() as u64;
    reader.at(start, &mut tail)?;
    let pos = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| tail[i..].starts_with(b"PK\x05\x06") && i + 22 + le16(&tail[i + 20..]) as usize == tail.len())
        .ok_or_else(|| invalid("ZIP 中央目录结束记录缺失或截断"))?;
    let end = &tail[pos..];
    let boundary = start + pos as u64;
    let ordinary = Directory::regular(end, boundary)?;
    let mut locator = [0; 20];
    if boundary >= 20 {
        reader.at(boundary - 20, &mut locator)?;
    }
    if locator.starts_with(b"PK\x06\x07") {
        return extended(reader, &locator, boundary)?.bounds();
    }
    ordinary.bounds()
}

struct Local {
    offset: Option<u64>,
    disk: u32,
}

impl Local {
    // 顺序来自 ZIP 规范而非扩展长度：解包长、压缩长、偏移、磁盘号。
    fn large(&mut self, h: &[u8], mut fields: &[u8]) -> io::Result<()> {
        for size in [&h[24..], &h[20..]] {
            if le32(size) == u32::MAX {
                take(&mut fields, 8)?;
            }
        }
        if self.offset.is_none() {
            self.offset = Some(le64(take(&mut fields, 8)?));
        }
        if self.disk == u16::MAX as u32 {
            self.disk = le32(take(&mut fields, 4)?);
        }
        Ok(())
    }
}

// 每次只消费当前字段长度，明确区分字段缺失与数值零。
fn take<'a>(fields: &mut &'a [u8], len: usize) -> io::Result<&'a [u8]> {
    let (value, rest) = fields.split_at_checked(len).ok_or_else(|| invalid("ZIP 扩展字段截断"))?;
    *fields = rest;
    Ok(value)
}

// ZIP64 扩展字段只为旧头部达到上限的字段保留空间，不能把尺寸当作本地头部偏移。
fn local_offset(header: &[u8], mut extra: &[u8]) -> io::Result<u64> {
    let offset = le32(&header[42..]);
    // 旧字段满值是扩展位置的哨兵，零才是有效的首成员偏移。
    let mut local = Local { offset: (offset != u32::MAX).then_some(offset as u64), disk: le16(&header[34..]) as u32 };
    while !extra.is_empty() {
        let descriptor = take(&mut extra, 4)?;
        let value = take(&mut extra, le16(&descriptor[2..]) as usize)?;
        match le16(descriptor) {
            1 => local.large(header, value)?,
            // Unicode 路径扩展同样不能引入 NUL 或反斜杠，不能只检查传统文件名。
            0x7075 if value.len() >= 5 => check_name(&value[5..])?,
            _ => (),
        }
    }
    if local.disk != 0 {
        return Err(disk_error());
    }
    local.offset.ok_or_else(|| invalid("ZIP64 文件偏移缺失"))
}

// libarchive 可把 DOS 写入器生成的反斜杠改成斜杠，在规范化之前就拒绝。
fn check_name(name: &[u8]) -> io::Result<()> {
    if name.is_empty() || name.contains(&0) || name.contains(&b'\\') {
        return Err(invalid("ZIP 原始路径为空、含 NUL 或反斜杠"));
    }
    Ok(())
}

struct Names {
    central: Vec<u8>,
    local: Vec<u8>,
    extra: Vec<u8>,
}

impl Names {
    fn header(&mut self, stream: &mut BufReader<Parts<'_>>, header: &[u8]) -> io::Result<usize> {
        if !header.starts_with(b"PK\x01\x02") {
            return Err(invalid("ZIP 中央目录成员头损坏"));
        }
        // 同时拦截普通加密、强加密和目录加密相关标志。
        if le16(&header[8..]) & 0x2041 != 0 {
            return Err(invalid("不支持加密 ZIP"));
        }
        // 未知方法即使声明零长度也必须失败，不能借空条目绕过解码器检查。
        if !matches!(le16(&header[10..]), 0 | 8 | 12 | 14 | 93 | 95 | 98) {
            return Err(invalid("不支持的 ZIP 压缩方法"));
        }
        // 字段长度由 16 位字段给定，路径缓冲和扩展缓冲跨成员复用。
        self.central.resize(le16(&header[28..]) as usize, 0);
        self.extra.resize(le16(&header[30..]) as usize, 0);
        let comment = le16(&header[32..]) as usize;
        stream.read_exact(&mut self.central)?;
        stream.read_exact(&mut self.extra)?;
        stream.seek_relative(comment as i64)?;
        check_name(&self.central)?;
        Ok(46 + self.central.len() + self.extra.len() + comment)
    }

    fn compare_local(&mut self, reader: &Parts<'_>, header: &[u8], boundary: u64) -> io::Result<()> {
        let local = local_offset(header, &self.extra)?;
        // 本地头和文件名必须位于中央目录之前，不能把目录自身解释为数据区。
        if local.checked_add(30 + self.central.len() as u64).is_none_or(|end| end > boundary) {
            return Err(invalid("ZIP 本地记录越界"));
        }
        // 本地头与中央头描述同一成员，路径、通用标志、压缩方法必须一致。
        let mut h = [0; 30];
        reader.at(local, &mut h)?;
        if !h.starts_with(b"PK\x03\x04") || h[6..10] != header[8..12] || le16(&h[26..]) as usize != self.central.len() {
            return Err(invalid("ZIP 本地记录与中央目录不符"));
        }
        self.local.resize(self.central.len(), 0);
        reader.at(local + 30, &mut self.local)?;
        if self.local != self.central {
            return Err(invalid("ZIP 本地路径与中央目录不符"));
        }
        Ok(())
    }
}

// 在交给 C 解码器分配目录树之前预检完整中央目录，限制条目数且不保留第二棵树。
pub(super) fn validate(reader: &Parts<'_>) -> io::Result<usize> {
    let (offset, boundary, count) = directory(reader)?;
    // 独立预读游标让随后交给 libarchive 的输入保持在起始位置。
    let mut directory = BufReader::new(reader.clone());
    directory.seek(SeekFrom::Start(offset))?;
    let mut pos = offset;
    let mut names = Names { central: Vec::new(), local: Vec::new(), extra: Vec::new() };
    for _ in 0..count {
        let mut h = [0; 46];
        directory.read_exact(&mut h)?;
        let size = names.header(&mut directory, &h)?;
        pos = pos.checked_add(size as u64).filter(|&n| n <= boundary).ok_or_else(|| invalid("ZIP 成员越出中央目录"))?;
        names.compare_local(reader, &h, offset)?;
    }
    // 过少的记录计数不能掩盖额外的中央成员。
    if pos != boundary {
        return Err(invalid("ZIP 中央目录成员数量不符"));
    }
    Ok(count)
}
