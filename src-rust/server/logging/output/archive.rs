//! 旧版单成员 gzip 只读兼容；历史解压使用有界文本窗口。

use super::{WINDOW_BYTES, history_lines};
use flate2::bufread::GzDecoder;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Take},
};

const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;
// 无可选头字段的 gzip 至少有 10 字节头、2 字节 DEFLATE 正文和 8 字节尾。
const GZIP_MIN_BYTES: u64 = 20;

pub(super) fn tail(mut file: File, encoded_len: u64) -> io::Result<Vec<String>> {
    let len = declared_size(&mut file, encoded_len)?;
    let mut decoder = GzDecoder::new(BufReader::new(file.take(encoded_len + 1)));
    let (bytes, truncated) = decoded_window(&mut decoder, len)?;
    validate_end(decoder)?;
    history_lines(&bytes, truncated)
}

pub(super) fn decoded_window(decoder: &mut impl Read, len: u64) -> io::Result<(Vec<u8>, bool)> {
    // 调用者先校验声明长度；跳过旧前缀，只为尾部申请空间。
    let start = len.saturating_sub((WINDOW_BYTES + 1) as u64);
    if io::copy(&mut decoder.by_ref().take(start), &mut io::sink())? != start {
        return Err(invalid());
    }
    let mut bytes = Vec::with_capacity((len - start) as usize);
    decoder.by_ref().take(len - start).read_to_end(&mut bytes)?;
    // 多读一次以驱动解码器验证结尾，并拒绝超过声明长度的正文。
    if bytes.len() as u64 != len - start || decoder.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    Ok((bytes, start > 0))
}

fn declared_size(file: &mut File, encoded_len: u64) -> io::Result<u64> {
    if !(GZIP_MIN_BYTES..=MAX_PART_BYTES).contains(&encoded_len) {
        return Err(invalid());
    }
    let mut field = [0; 4];
    file.read_exact(&mut field)?;
    // 仅接受写者生成的单成员固定头；不能让伪造头中的名称或注释扩大缓冲。
    if field != [0x1f, 0x8b, 8, 0] {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(encoded_len - 4))?;
    file.read_exact(&mut field)?;
    let len = u64::from(u32::from_le_bytes(field));
    if len > MAX_PART_BYTES {
        return Err(invalid());
    }
    file.rewind()?;
    Ok(len)
}

fn validate_end(decoder: GzDecoder<BufReader<Take<File>>>) -> io::Result<()> {
    let mut raw = decoder.into_inner();
    // 单成员正文后的额外字节既可能留在缓冲内，也可能尚未读取。
    if !raw.fill_buf()?.is_empty() || raw.get_ref().limit() != 1 {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "日志归档损坏或超出读取上限")
}
