//! 每路最多保留前 4 MiB 字节，独立于统一日志的解析和限流。
use super::*;
use crate::server::filesystem::open_existing;
use rustix::fs::{Mode, OFlags, openat};
use std::{fs::File, io::Write, os::unix::fs::MetadataExt, path::Path};

const LIMIT: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct Output {
    file: Option<File>,
    written: usize,
    failed: bool,
    truncated: bool,
}

impl Output {
    fn append(&mut self, bytes: &[u8], dir: &File, name: &str) -> io::Result<()> {
        // 按字节计算剩余额度，不会在无效 UTF-8 处改变正文。
        let n = bytes.len().min(LIMIT - self.written);
        self.truncated |= n < bytes.len();
        // 有正文才创建文件。叶子路径碰撞时禁用这一条流，另一条继续保存。
        if n == 0 || self.failed {
            return Ok(());
        }
        if self.file.is_none() {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
            self.file = Some(openat(dir, name, flags, Mode::RUSR | Mode::WUSR)?.into());
        }
        self.file.as_mut().unwrap().write_all(&bytes[..n])?;
        self.written += n;
        Ok(())
    }
}

pub(super) struct Raw {
    dir: Option<File>,
    names: [String; 2],
    streams: [Output; 2],
}

fn pin(target: &Value) -> Option<File> {
    let dir = open_existing(Path::new(target["directory"].as_str()?)).ok()?;
    let meta = dir.metadata().ok()?;
    // 原始日志目录由宿主签出，跨进程必须仍指向同一个目录对象。
    if target["device"].as_str()?.parse::<u64>().ok()? != meta.dev() || target["inode"].as_str()?.parse::<u64>().ok()? != meta.ino() {
        return None;
    }
    Some(dir)
}

impl Raw {
    pub(super) fn new(target: &Value) -> Self {
        let stem = target["stem"].as_str().unwrap_or_default();
        // 文件名仅允许单一叶子，防止 openat 越出已核验目录。
        let valid = !stem.is_empty() && !stem.contains(['/', '\0']);
        let names = ["stdout", "stderr"].map(|source| format!("{stem}.{source}.log"));
        Self { dir: if valid { pin(target) } else { None }, names, streams: Default::default() }
    }

    pub(super) fn append(&mut self, index: usize, bytes: &[u8]) {
        // 无法固定目录时仍保留未完成状态，退出时上报。
        let Some(dir) = &self.dir else { return };
        let stream = &mut self.streams[index];
        if stream.append(bytes, dir, &self.names[index]).is_err() {
            stream.failed = true
        }
    }

    pub(super) fn finish(self, complete: bool) -> Value {
        // 恰好达到额度不等于截断。后代持有管道写端时也不能声称已完整采集。
        let incomplete = !complete || self.dir.is_none() || self.streams.iter().any(|stream| stream.failed);
        json!({"truncated":self.streams.iter().any(|stream|stream.truncated),"incomplete":incomplete})
    }
}
