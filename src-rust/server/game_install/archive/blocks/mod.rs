//! 从已校验的独立 Zstandard 压缩块重组普通游戏文件。

mod checkpoints;
mod pool;
mod recover;
use super::invalid;
use crate::server::game_install::{
    manifest::ChunkFile,
    transfer::{Stamp, Verified},
};
pub(in crate::server::game_install) use checkpoints::Checkpoints;
use md5::{Digest, Md5};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    fs::File,
    io::{self, BufReader, Read, Write},
};
use zstd::zstd_safe::{DCtx, ResetDirective};

// 与 Sophon 索引采用相同的 32 MiB 窗口上限；窗口不随文件大小增长。
const WINDOW_LOG: u32 = 25;

// 摘要绑定写入时的文件身份；封印只需重新核对元数据，不再读取成品正文。
pub(in crate::server::game_install) type WrittenFiles<'a> = HashMap<&'a str, (Stamp, [u8; 32])>;

pub(in crate::server::game_install) use pool::{Target, expand};

fn assemble(
    (verified, file): (&Verified, &ChunkFile),
    mut output: File,
    (scratch, meter): (&mut Scratch<'_>, &AtomicU64),
) -> io::Result<(Stamp, [u8; 32])> {
    let mut sha256 = Sha256::new();
    // 部署额外记录本地 SHA-256 与进度；原地发布只需正文的官方摘要。
    let observe = |bytes: &[u8]| {
        sha256.update(bytes);
        meter.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    };
    construct((|i| verified.open_member(i), file), &mut output, (scratch, observe))?;
    // 正文同步成功后才能把此文件交给部署检查点事务。
    output.sync_all()?;
    Ok((Stamp::capture(&output)?, sha256.finalize().into()))
}

// 外部发布只消费校验后的描述符，不需要重组结果的部署检查点。
pub(in crate::server::game_install) fn assemble_one(
    (open, file): (impl Fn(usize) -> io::Result<File>, &ChunkFile),
    output: &mut File,
    stop: &dyn Fn() -> bool,
) -> io::Result<()> {
    let context = DCtx::try_create().ok_or_else(|| invalid("无法分配重组解码窗口"))?;
    let mut scratch = Scratch { context, buffer: [0; 64 * 1024], stop };
    construct((open, file), output, (&mut scratch, |_: &[u8]| {}))
}

fn construct(
    (open, file): (impl Fn(usize) -> io::Result<File>, &ChunkFile),
    output: &mut File,
    (scratch, mut observe): (&mut Scratch<'_>, impl FnMut(&[u8])),
) -> io::Result<()> {
    // 摘要覆盖写入成品的有序字节，不能用压缩介质摘要替代。
    let mut md5 = Md5::new();
    let mut consume = |bytes: &[u8]| {
        output.write_all(bytes)?;
        md5.update(bytes);
        observe(bytes);
        Ok(())
    };
    for (index, block) in file.blocks.iter().enumerate() {
        let result = open(block.asset).and_then(|input| scratch.append(input, block.bytes, &mut consume));
        result.map_err(|e| io::Error::new(e.kind(), format!("第 {} 块：{e}", index + 1)))?;
    }
    let actual = u128::from_be_bytes(md5.finalize().into());
    if u128::from_str_radix(&file.md5, 16) != Ok(actual) || output.metadata()?.len() != file.size {
        return Err(invalid("文件长度或 MD5 与声明不符"));
    }
    Ok(())
}

struct Scratch<'a> {
    context: DCtx<'static>,
    buffer: [u8; 64 * 1024],
    stop: &'a dyn Fn() -> bool,
}

impl Scratch<'_> {
    fn append(&mut self, input: File, mut remaining: u64, mut consume: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        // 每个块都是独立帧，丢弃前一帧状态，但保留窗口分配。
        self.context.reset(ResetDirective::SessionOnly).map_err(|code| invalid(zstd::zstd_safe::get_error_name(code)))?;
        // 压缩输入仍取自已冻结的介质句柄，重组不重新寻找磁盘同名文件。
        let input = BufReader::new(input);
        let mut decoder = zstd::stream::read::Decoder::with_context(input, &mut self.context);
        decoder.window_log_max(WINDOW_LOG)?;
        while remaining != 0 {
            if (self.stop)() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "文件重组已中断"));
            }
            let len = remaining.min(self.buffer.len() as u64) as usize;
            decoder.read_exact(&mut self.buffer[..len])?;
            consume(&self.buffer[..len])?;
            remaining -= len as u64;
        }
        // 精确填满缓冲不等于结束；再探测一个字节，同时检查完整帧尾。
        if decoder.read(&mut [0])? != 0 {
            return Err(invalid("块解码长度超过声明"));
        }
        Ok(())
    }
}
