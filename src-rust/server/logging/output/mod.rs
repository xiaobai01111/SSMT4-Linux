//! 会话分卷持有独占文件锁；所有归档入口共用相同的目录项校验。

use crate::server::filesystem::descriptor;
use rustix::fs::{FlockOperation, Mode, OFlags, flock, openat};
use std::{
    fs::{self, File, Metadata},
    io,
    os::unix::fs::{FileExt, MetadataExt},
};
use time::{Date, Month};
use uuid::Uuid;

mod archive;
mod bundle;
mod cache_cleanup;
mod history;
mod history_projection;
mod maintenance;
mod session;
pub(crate) use cache_cleanup::{cache_release, cache_scan};
use history::{WINDOW_BYTES, history_lines};
pub(super) use history::{log_file, log_files};
pub(super) use session::Session;

#[cfg(test)]
use history::{WINDOW_LINES, list, newest_first, read_in};
#[cfg(test)]
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) struct LogFile {
    file: File,
    // 新目录项需要在数据发布前持久化；失败时不能改用另一个名字。
    published: bool,
    // 记录最后一条完整日志的字节边界，写入异常后按它修复。
    complete: u64,
    needs_repair: bool,
}

impl LogFile {
    fn create_part(directory: &File, name: &str) -> io::Result<Self> {
        // 重复会话号或卷号都不得截断已有日志。
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let file: File = openat(directory, name, flags, Mode::RUSR | Mode::WUSR)?.into();
        // 文件锁随分片而非目录锁持有，保留策略才能区分活跃卷和已关闭的卷。
        flock(&file, FlockOperation::LockExclusive)?;
        Ok(Self { file, published: false, complete: 0, needs_repair: false })
    }

    fn append_batch(&mut self, dir: &File, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !bytes.ends_with(b"\n") {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "日志批次必须以完整行结束"));
        }
        self.publish(dir)?;
        self.repair()?;
        self.write_batch(bytes)
    }

    fn write_batch(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut pos = 0;
        // 显式偏移使重试不会受共享游标影响，短写后从已提交的字节继续。
        while pos < bytes.len() {
            match self.file.write_at(&bytes[pos..], self.complete + pos as u64) {
                Ok(0) => return self.preserve_complete_prefix(&bytes[..pos], io::ErrorKind::WriteZero.into()),
                Ok(n) => pos += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return self.preserve_complete_prefix(&bytes[..pos], error),
            }
        }
        self.complete += pos as u64;
        Ok(())
    }

    fn flush(&mut self, dir: &File) -> io::Result<()> {
        self.publish(dir)?;
        self.repair()?;
        self.file.sync_data()
    }

    fn publish(&mut self, dir: &File) -> io::Result<()> {
        if !self.published {
            // 同步失败后保留同一文件，后续批次不另建会话文件。
            dir.sync_all()?;
            self.published = true;
        }
        Ok(())
    }

    fn repair(&mut self) -> io::Result<()> {
        // 修复失败仍保留边界；下一次写入或关闭再次截断。
        if self.needs_repair {
            self.file.set_len(self.complete)?;
            self.needs_repair = false;
        }
        Ok(())
    }

    fn preserve_complete_prefix(&mut self, written: &[u8], error: io::Error) -> io::Result<()> {
        // 批写可能只写完其中几行，不得丢弃已到达设备的完整记录。
        let complete = written.iter().rposition(|&b| b == b'\n').map_or(0, |n| n + 1);
        self.complete += complete as u64;
        self.needs_repair = complete != written.len();
        self.repair()?;
        Err(error)
    }
}

impl Drop for LogFile {
    fn drop(&mut self) {
        // fork 的临时继承描述符不能延长已经关闭的文件锁。
        let _ = flock(&self.file, FlockOperation::Unlock);
    }
}

fn valid_session(id: &str) -> bool {
    // 重新编码排除别名，确保同一个会话只有一种文件名拼法。
    Uuid::parse_str(id).is_ok_and(|uuid| uuid.get_version_num() == 4 && uuid.hyphenated().encode_lower(&mut Uuid::encode_buffer()) == id)
}

fn log_stem(name: &str) -> Option<&str> {
    // 只接受规范会话号和正的轮转编号；旧版目录、归档和原始日志不参与。
    let stem = plain_name(name).strip_suffix(".log")?;
    let (date, session) = stem.split_once("-[")?;
    let (id, part) = session.split_once(']')?;
    calendar_date(date)?;
    if !valid_session(id) || !valid_part(part) {
        return None;
    }
    Some(stem)
}

fn plain_name(name: &str) -> &str {
    name.strip_suffix(".gz").unwrap_or(name)
}

fn valid_part(part: &str) -> bool {
    // 第一卷不带编号；后续固定宽度便于按名称顺序比较卷号。
    part.is_empty() || part.strip_prefix('-').is_some_and(|n| digits(n, 10) && n.parse::<u32>().is_ok_and(|number| number > 0))
}

fn calendar_date(date: &str) -> Option<Date> {
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    if !digits(year, 4) || !digits(month, 2) || !digits(day, 2) {
        return None;
    }
    let (year, month, day) = (year.parse().ok()?, month.parse::<u8>().ok()?, day.parse().ok()?);
    Date::from_calendar_date(year, Month::try_from(month).ok()?, day).ok()
}

fn digits(part: &str, length: usize) -> bool {
    part.len() == length && part.as_bytes().iter().all(u8::is_ascii_digit)
}

fn private_file(meta: &Metadata) -> bool {
    // 只接受当前用户的私有文件，且拒绝硬链接指向别处的 inode。
    meta.is_file() && meta.nlink() == 1 && meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0
}

fn managed(entry: fs::DirEntry) -> io::Result<Option<(String, Metadata)>> {
    // 目录中还可能有其它应用的文件；只有符合两种命名协议的目录项才纳入。
    let Ok(name) = entry.file_name().into_string() else {
        return Ok(None);
    };
    if log_stem(&name).is_none() && !bundle::is_name(&name) {
        return Ok(None);
    }
    Ok(private_metadata(entry.metadata())?.map(|meta| (name, meta)))
}

fn private_metadata(result: io::Result<Metadata>) -> io::Result<Option<Metadata>> {
    match result {
        Ok(meta) if private_file(&meta) => Ok(Some(meta)),
        Ok(_) => Ok(None),
        // 非协作清理可能发生在目录枚举和读取元数据之间。
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn open_private(dir: &File, name: &str) -> io::Result<(File, Metadata)> {
    // O_PATH 不打开设备或等待 FIFO；读取和加锁只能引用已验证的 inode。
    let pin: File = openat(dir, name, OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW, Mode::empty())?.into();
    let meta = pin.metadata()?;
    if !private_file(&meta) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let file = File::open(descriptor(&pin))?;
    Ok((file, meta))
}

#[cfg(test)]
mod bundle_tests;
#[cfg(test)]
mod maintenance_tests;
#[cfg(test)]
mod tests;
