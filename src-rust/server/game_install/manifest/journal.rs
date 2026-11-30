//! plan.json 的摘要绑定确切字节（包括空白），恢复时不能重选活动资源里的最新表。

use super::{Plan, invalid};
use crate::server::filesystem::{descriptor, write_at};
use rustix::{
    fs::{Mode, OFlags, ResolveFlags, openat2},
    process::geteuid,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    os::unix::fs::MetadataExt,
};

const NAME: &str = "plan.json";
// 限制的是规范化后的元数据，不是受管游戏的下载字节数。
pub(super) const PLAN_LIMIT: u64 = 512 * 1024 * 1024;

// 缓冲层位于散列层外侧，避免 JSON 逐字符序列化时产生零碎的磁盘写入。
struct Hashed<T> {
    data: T,
    hash: Sha256,
    length: u64,
}

impl<T> Hashed<T> {
    fn new(data: T) -> Self {
        Self { data, hash: Sha256::new(), length: 0 }
    }

    fn observe(&mut self, bytes: &[u8]) -> io::Result<()> {
        // 打开时的大小检查挡不住并发追加，限额同时跟随实际读写字节计数。
        self.length += bytes.len() as u64;
        if self.length > PLAN_LIMIT {
            return Err(invalid("冻结安装元数据超出限额"));
        }
        self.hash.update(bytes);
        Ok(())
    }

    fn digest(self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for b in self.hash.finalize() {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
        out
    }
}

impl<T: Write> Write for Hashed<T> {
    #[rustfmt::skip]
    fn write /* 仅对内层确认写入的字节累计摘要。 */ (&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.data.write(bytes)?;
        self.observe(&bytes[..n])?;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.data.flush()
    }
}

impl<T: Read> Read for Hashed<T> {
    #[rustfmt::skip]
    fn read /* 短读时不能把未填充的缓冲区计入摘要。 */ (&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(bytes)?;
        self.observe(&bytes[..n])?;
        Ok(n)
    }
}

fn pinned(task: &File) -> io::Result<File> {
    // O_PATH 不会打开设备/FIFO；重开普通文件时只引用已固定的同卷 inode。
    let flags = OFlags::PATH | OFlags::CLOEXEC;
    let policy = ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV | ResolveFlags::BENEATH;
    let fd = File::from(openat2(task, NAME, flags, Mode::empty(), policy)?);
    let meta = fd.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        return Err(invalid("冻结计划不是本用户的独立普通文件"));
    }
    if meta.len() > PLAN_LIMIT {
        return Err(invalid("冻结安装元数据超出限额"));
    }
    let stream = File::open(descriptor(&fd))?;
    Ok(stream)
}

impl Plan {
    pub(crate) fn save(&self, task: &File) -> io::Result<String> {
        let mut digest = String::new();
        // 摘要与落盘共用一次序列化；只有原子发布和父目录同步成功才返回授权值。
        write_at(task, OsStr::new(NAME), |file| {
            let mut output = Hashed::new(file);
            let mut writer = BufWriter::new(&mut output);
            serde_json::to_writer(&mut writer, self)?;
            writer.flush()?;
            drop(writer);
            digest = output.digest();
            Ok(())
        })?;
        Ok(digest)
    }

    /// 调用者来自父日志而非桌面 IPC，返回计划前保证读取和摘要消费的是同一串字节。
    pub(crate) fn load(task: &File, expected_sha256: &str) -> io::Result<Self> {
        Self::inspect(task, expected_sha256).map(|(plan, _)| plan)
    }

    // 盘点复用通过摘要认证的句柄，不用计划路径另行计量可能已被替换的文件。
    pub(in crate::server::game_install) fn inspect(task: &File, expected_sha256: &str) -> io::Result<(Self, File)> {
        let file = pinned(task)?;
        Self::read_verified(&file, expected_sha256).map(|plan| (plan, file))
    }

    pub(in crate::server::game_install) fn read_verified(file: impl Read, expected_sha256: &str) -> io::Result<Self> {
        let mut input = Hashed::new(file);
        let mut plan: Self = serde_json::from_reader(BufReader::new(&mut input))?;
        // 确认整个输入摘要后才校验业务字段，不把解析成功当成授权。
        if input.digest() != expected_sha256 {
            return Err(invalid("冻结的 plan.json 与父任务摘要不符"));
        }
        // 冻结后计划必须已经去重、总数闭合，不把磁盘 edit 当成新发布项接受。
        let before = (plan.assets.len(), plan.total_size);
        plan.normalize()?;
        if before != (plan.assets.len(), plan.total_size) {
            return Err(invalid("冻结计划不是规范化的完整游戏树"));
        }
        Ok(plan)
    }
}
