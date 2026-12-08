//! 校验游戏树中的登记成员。Prefix 只可读取收据明确选中的单个入口，不得遍历。

use super::{Member, Sum, cancelled, invalid};
use crate::UiIssue;
use crate::server::{
    download::hash_span,
    game_install::{deploy::regular, manifest, rules::Applied, transfer::Stamp},
    task_cache,
};
use sha2::Digest;
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

// 同一组来源摘要可能同时使用两种算法，MD5 只用于匹配发布方声明，不充当安装身份。
fn matches(digest: &[u8], expected: &str) -> bool {
    let digits = b"0123456789abcdef";
    digest.len() * 2 == expected.len()
        && digest.iter().zip(expected.as_bytes().as_chunks::<2>().0).all(|(&b, hex)| {
            hex[0].to_ascii_lowercase() == digits[(b >> 4) as usize] && hex[1].to_ascii_lowercase() == digits[(b & 15) as usize]
        })
}

fn mismatch(path: &str, reason: &str) -> UiIssue {
    UiIssue::new("GAME_VERIFY_FILE_MISMATCH", format!("校验游戏文件 {path}：{reason}"))
}

// 一轮校验仅分配一份 MD5 读取缓冲；文件即使超过内存也不增加空间开销。
pub(super) struct Verifier<'a> {
    game: &'a File,
    pub drive: Option<&'a File>,
    pub overlay: Option<Applied>,
    pub stop: &'a dyn Fn() -> bool,
    pub progress: Option<&'a mut dyn FnMut() -> io::Result<()>>,
    buffer: [u8; 64 * 1024],
}
impl<'a> Verifier<'a> {
    pub fn new(game: &'a File, stop: &'a dyn Fn() -> bool) -> Self {
        Self { game, stop, drive: None, progress: None, overlay: None, buffer: [0; 64 * 1024] }
    }

    pub fn member(&mut self, row: Member<'_>) -> io::Result<()> {
        // 取消检查先于打开成员；若校验失败，进度不记为这个成员已完成。
        cancelled(self.stop)?;
        self.check(row).map_err(|e| {
            if UiIssue::from_io(&e).is_some() { e } else { io::Error::new(e.kind(), format!("校验游戏文件 {}：{e}", row.0)) }
        })?;
        if let Some(notify) = &mut self.progress {
            notify()?;
        }
        Ok(())
    }

    fn baseline(&self, path: &str) -> io::Result<File> {
        if let Some(relative) = path.strip_prefix("C:/") {
            let drive = self.drive.ok_or_else(|| invalid("安装收据未授权校验前缀入口"))?;
            return pinned(drive, relative);
        }
        // 已应用资源规则时，登记摘要仍指向原件；由规则账本给出已固定的原件位置。
        let source = self.overlay.as_ref().map(|state| state.original(path)).transpose()?.flatten();
        let (dir, name) = source.unwrap_or((self.game, path));
        pinned(dir, name)
    }

    fn open_member(&self, path: &str) -> io::Result<File> {
        manifest::validate_path(path.strip_prefix("C:/").unwrap_or(path))?;
        // 同一条界面诊断既可代表缺件也可代表坏件；保留实际 I/O 类别供调用方区分。
        self.baseline(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => io::Error::new(e.kind(), mismatch(path, "缺少安装时登记的文件")),
            _ => e,
        })
    }

    fn check(&mut self, Member(path, size, hash): Member<'_>) -> io::Result<()> {
        let file = self.open_member(path)?;
        let before = Stamp::capture(&file)?;
        check_metadata(&file, (path, size))?;
        // 读取范围固定为登记长度，两种算法的结果均与来源声明比较。
        let ok = match hash {
            Sum::Md5(expected) => matches(&self.md5(&file, size)?, expected),
            Sum::Sha256(expected) => matches(&hash_span(&file, 0..size, self.stop)?, expected),
        };
        if !ok {
            return Err(io::Error::new(io::ErrorKind::InvalidData, mismatch(path, "内容摘要与安装基线不符")));
        }
        // 防止扫描期间移走原 inode 后以同名新文件取得成功结果。
        if before != Stamp::capture(&self.baseline(path)?)? {
            return Err(invalid("校验过程中被替换或修改"));
        }
        Ok(())
    }

    fn md5(&mut self, file: &File, size: u64) -> io::Result<[u8; 16]> {
        let mut source = file.take(size);
        let mut digest = md5::Md5::new();
        // 只消费预期长度，避免不停追加的损坏文件占住工人。
        while source.limit() > 0 {
            cancelled(self.stop)?;
            let n = source.read(&mut self.buffer)?;
            // 限额尚未耗尽且提前读空说明文件在初次 stat 后已变短。
            if n == 0 {
                return Err(invalid("读取时文件被截短"));
            }
            digest.update(&self.buffer[..n]);
        }
        Ok(digest.finalize().into())
    }
}

fn check_metadata(file: &File, (path, size): (&str, u64)) -> io::Result<()> {
    let meta = file.metadata()?;
    // 其他用户可写的文件无法从这一轮只读扫描得出稳定结论。
    if meta.mode() & 0o022 != 0 {
        return Err(invalid("游戏文件可被其他用户写入"));
    }
    // 先核对长度再读摘要；不把截断或增长后恰好相同的前缀当作整件。
    if meta.len() != size {
        return Err(io::Error::new(io::ErrorKind::InvalidData, mismatch(path, "长度与安装基线不符")));
    }
    Ok(())
}

fn pinned(game: &File, name: &str) -> io::Result<File> {
    // 内核一次 openat2 不能接收超过 PATH_MAX 的文本，超长但合法的内层路径分步固定。
    if name.len() < libc::PATH_MAX as usize {
        return regular(game, Path::new(name));
    }
    let path = Path::new(name);
    let mut dir = game.try_clone()?;
    // 逐级打开仍使用同卷目录约束，并由 regular 对最后一级做文件身份检查。
    for part in path.parent().ok_or_else(|| invalid("缺少文件目录"))? {
        dir = task_cache::local_child(&dir, part)?;
    }
    regular(&dir, path.file_name().ok_or_else(|| invalid("缺少叶文件名"))?.as_ref())
}
