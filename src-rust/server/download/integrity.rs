//! 读取固定的暂存句柄，验证外部摘要并生成独立的本地发布凭据。

use super::{ChunkManifest, DownloadSpec, Integrity};
use sha2::{Digest, Sha256};
use std::{fs::File, io, os::unix::fs::FileExt};

// 哈希存储与下载片配置的宽度无关。每个任务持有一个小缓冲。
const BUFFER: usize = 32 * 1024;

// 内容或布局冲突与暂存文件 I/O 失败保留不同的错误类别。
fn mismatch(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn hash_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// 网络返回整块后才调用。只有覆盖声明区间的正确摘要可以进入暂存文件。
pub(super) fn verify_chunk(spec: &DownloadSpec, offset: u64, bytes: &[u8]) -> io::Result<()> {
    let Some(manifest) = &spec.chunks else {
        return Ok(());
    };
    // 只接受调用方清单提供的摘要；响应头不能改变信任状态。
    let expected = chunk_at(manifest, offset, bytes.len())?;
    compare(&hash_bytes(bytes), expected, "可信分块 SHA-256 不匹配")
}

fn chunk_at(manifest: &ChunkManifest, offset: u64, size: usize) -> io::Result<&[u8; 32]> {
    // 先验证半开区间，再使用块号取得可信摘要。末尾可能比常规分块短。
    let width = u64::from(manifest.chunk_size);
    let length = manifest.length.saturating_sub(offset).min(width);
    if width == 0 || !offset.is_multiple_of(width) || length == 0 || size as u64 != length {
        return Err(mismatch("可信分块的区间或长度不匹配"));
    }
    let index = usize::try_from(offset / width).map_err(|_| mismatch("可信分块号超出范围"))?;
    let expected = manifest.hashes.get(index);
    expected.ok_or_else(|| mismatch("对应的可信分块摘要缺失"))
}

fn compare(actual: &[u8; 32], expected: &[u8; 32], error: &'static str) -> io::Result<()> {
    if actual == expected { Ok(()) } else { Err(mismatch(error)) }
}

// Scan 独占校验游标，但只借用文件和取消来源。
struct Scan<'a> {
    file: &'a File,
    stop: &'a dyn Fn() -> bool,
    position: u64,
    buffer: [u8; BUFFER],
}

impl Scan<'_> {
    // 读取前允许暂停或取消，已经交给发布阶段时由任务控制器裁决。
    fn check_stop(&self) -> io::Result<()> {
        if (self.stop)() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文件校验已停止"));
        }
        Ok(())
    }

    /// 使用定位读取，校验过程中不改变暂存句柄的共享偏移。
    fn consume(&mut self, end: u64, mut update: impl FnMut(&[u8])) -> io::Result<()> {
        while self.position < end {
            self.check_stop()?;
            // 最后一次读可能短于缓冲，但拿不齐预定字节即失败。
            let count = (end - self.position).min(BUFFER as u64) as usize;
            let bytes = &mut self.buffer[..count];
            self.file.read_exact_at(bytes, self.position)?;
            update(bytes);
            self.position += count as u64;
        }
        Ok(())
    }

    fn chunks(&mut self, manifest: &ChunkManifest, whole: &mut Sha256) -> io::Result<()> {
        let width = u64::from(manifest.chunk_size);
        for expected in &manifest.hashes {
            let end = self.position.saturating_add(width).min(manifest.length);
            // 同一份有界缓冲同时贡献给整文件和本块 SHA-256。
            let mut chunk = Sha256::new();
            self.consume(end, |bytes| {
                whole.update(bytes);
                chunk.update(bytes);
            })?;
            compare(&chunk.finalize().into(), expected, "可信分块 SHA-256 不匹配")?;
        }
        Ok(())
    }
}

// 文件长度、调用方期望和块清单的覆盖边界必须相容。
/// 本地恢复摘要也按固定 FD 的半开范围计算，文件结束不足是读取错误。
pub(crate) fn hash_span(file: &File, span: std::ops::Range<u64>, stop: &dyn Fn() -> bool) -> io::Result<[u8; 32]> {
    let mut scan = Scan { file, stop, position: span.start, buffer: [0; BUFFER] };
    let mut digest = Sha256::new();
    scan.consume(span.end, |bytes| digest.update(bytes))?;
    scan.check_stop()?;
    Ok(digest.finalize().into())
}

fn scan_length(file: &File, spec: &DownloadSpec) -> io::Result<u64> {
    let length = file.metadata()?.len();
    let chunk_length = spec.chunks.as_ref().map(|chunk| chunk.length);
    if [spec.expected_length, chunk_length].into_iter().flatten().any(|expected| expected != length) {
        return Err(mismatch("暂存文件长度不符合下载请求"));
    }
    Ok(length)
}

/// 无外部摘要时也生成发布用本地摘要，调用方可据此对账改名已完成的文件。
pub(super) fn verify(file: &File, spec: &DownloadSpec, stop: &dyn Fn() -> bool) -> io::Result<([u8; 32], Integrity)> {
    let length = scan_length(file, spec)?;
    let mut scan = Scan { file, stop, position: 0, buffer: [0; BUFFER] };
    let whole = digest_body(&mut scan, spec, length)?;
    scan.check_stop()?;
    // 与开头快照比较，检测校验过程中发生的截断或者增长。
    if file.metadata()?.len() != length {
        return Err(mismatch("暂存文件长度在校验期间改变"));
    }
    let digest = whole.finalize().into();
    if let Some(expected) = &spec.sha256 {
        compare(&digest, expected, "可信整文件 SHA-256 不匹配")?;
    }
    Ok((digest, verdict(spec)))
}

fn digest_body(scan: &mut Scan<'_>, spec: &DownloadSpec, length: u64) -> io::Result<Sha256> {
    let mut whole = Sha256::new();
    if let Some(manifest) = &spec.chunks {
        // 先核对清单覆盖，再逐块读取并复用相同的滚动整文件摘要。
        manifest.validate(Some(length))?;
        scan.chunks(manifest, &mut whole)?;
    } else if let Some(expected) = spec.md5 {
        verify_official(scan, (length, &mut whole), expected)?;
    } else {
        scan.consume(length, |bytes| whole.update(bytes))?;
    }
    Ok(whole)
}

// 有官方或调用者约束才标 Verified；仅为恢复计算的本地摘要不够。
fn verdict(spec: &DownloadSpec) -> Integrity {
    if spec.sha256.is_some() || spec.md5.is_some() || spec.chunks.is_some() { Integrity::Verified } else { Integrity::Unverified }
}

fn verify_official(scan: &mut Scan<'_>, output: (u64, &mut Sha256), expected: [u8; 16]) -> io::Result<()> {
    let mut official = md5::Md5::new();
    let (length, whole) = output;
    // 发布对账仍需本地 SHA-256；与官方摘要共用一次读盘，不把 MD5 当作分块凭据。
    scan.consume(length, |bytes| {
        whole.update(bytes);
        official.update(bytes);
    })?;
    if <[u8; 16]>::from(official.finalize()) != expected {
        return Err(mismatch("官方整文件 MD5 不匹配"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "integrity_tests.rs"]
mod tests;
