//! 从已校验的独立 Zstandard 压缩块重组普通游戏文件。

mod checkpoints;
mod pool;
mod recover;
use super::invalid;
use crate::server::game_install::{
    manifest::{ChunkBlock, ChunkFile},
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

fn assemble((verified, file): (&Verified, &ChunkFile), output: File, scratch: &mut Scratch<'_>) -> io::Result<(Stamp, [u8; 32])> {
    // 使用目录句柄独占创建叶文件；空文件也走同样的摘要检查。
    let mut product = Product { output, md5: Md5::new(), sha256: Sha256::new() };
    // 冻结已经检查连续偏移和总量；这里逐块验证实际解码长度。
    for (index, block) in file.blocks.iter().enumerate() {
        scratch.append(verified, block, &mut product).map_err(|e| io::Error::new(e.kind(), format!("第 {} 块：{e}", index + 1)))?;
    }
    product.verify(&file.md5)
}

struct Product {
    output: File,
    md5: Md5,
    sha256: Sha256,
}

impl Product {
    fn append_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        // 散列覆盖实际写入成品的字节，而不是压缩介质的摘要。
        self.output.write_all(bytes)?;
        self.md5.update(bytes);
        self.sha256.update(bytes);
        Ok(())
    }

    fn verify(self, expected: &str) -> io::Result<(Stamp, [u8; 32])> {
        let actual = u128::from_be_bytes(self.md5.finalize().into());
        if u128::from_str_radix(expected, 16) != Ok(actual) {
            return Err(invalid("文件 MD5 与声明不符"));
        }
        // 正文同步成功后才能把此文件交给检查点事务。
        self.output.sync_all()?;
        Ok((Stamp::capture(&self.output)?, self.sha256.finalize().into()))
    }
}

struct Scratch<'a> {
    context: DCtx<'static>,
    buffer: [u8; 64 * 1024],
    bytes: &'a AtomicU64,
}

impl Scratch<'_> {
    fn append(&mut self, verified: &Verified, block: &ChunkBlock, product: &mut Product) -> io::Result<()> {
        // 每个块都是独立帧，丢弃前一帧状态，但保留窗口分配。
        self.context.reset(ResetDirective::SessionOnly).map_err(|code| invalid(zstd::zstd_safe::get_error_name(code)))?;
        // 压缩输入仍取自已冻结的介质句柄，重组不重新寻找磁盘同名文件。
        let input = BufReader::new(verified.open_member(block.asset)?);
        let mut decoder = zstd::stream::read::Decoder::with_context(input, &mut self.context);
        decoder.window_log_max(WINDOW_LOG)?;
        let mut remaining = block.bytes;
        while remaining != 0 {
            let len = remaining.min(self.buffer.len() as u64) as usize;
            decoder.read_exact(&mut self.buffer[..len])?;
            product.append_bytes(&self.buffer[..len])?;
            self.bytes.fetch_add(len as u64, Ordering::Relaxed);
            remaining -= len as u64;
        }
        // 精确填满缓冲不等于结束；再探测一个字节，同时检查完整帧尾。
        if decoder.read(&mut [0])? != 0 {
            return Err(invalid("块解码长度超过声明"));
        }
        Ok(())
    }
}
