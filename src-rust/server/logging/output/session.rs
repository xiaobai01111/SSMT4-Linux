//! 分卷以完整行提交；配额不够时只停止写盘，不影响实时和终端。

use super::{LogFile, maintenance};
use crate::logging::storage_policy::StoragePolicy;
use std::{fs::File, io, time::Instant};
use time::OffsetDateTime;

// 目录与卷状态分开借用，持目录锁时仍能换卷。
pub(in crate::server::logging) struct Session {
    dir: File,
    stream: Stream,
}

struct Stream {
    policy: StoragePolicy,
    stem: String,
    number: u32,
    // 会话累计字节不从盘上的卷倒算：旧卷可能已压缩或清理。
    bytes: u64,
    active: Option<Part>,
}

struct Part {
    file: LogFile,
    // 单调时钟判定轮转，不受系统时间跳变影响。
    opened: Instant,
}

impl Session {
    pub fn begin(dir: File, id: &str, policy: StoragePolicy) -> io::Result<Self> {
        // 日期是会话开始日期，跨过 UTC 午夜后也不改变归属。
        let stem = format!("{}-[{id}]", OffsetDateTime::now_utc().date());
        let mut stream = Stream { policy, stem, number: 0, bytes: 0, active: None };
        // 创建与清理串行；目录锁直到新文件取得文件锁才释放。
        locked(&dir, || stream.open_part(&dir))?;
        Ok(Self { dir, stream })
    }

    pub fn append_records(&mut self, bytes: &[u8], lines: u64) -> (u64, io::Result<()>) {
        let stream = &mut self.stream;
        // 自定义无限制策略可整批追加，不枚举目录也不额外扫描日志行。
        if !stream.policy.has_limits() {
            let result = write_sync(&mut stream.part_mut().file, &self.dir, bytes);
            return (if result.is_ok() { lines } else { 0 }, result);
        }
        // 预留与写入在同一次目录锁内，不让两个写者重复使用剩余配额。
        let mut confirmed = 0;
        let result = locked(&self.dir, || stream.write_parts(&self.dir, bytes, &mut confirmed));
        (confirmed, result)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        // 无待写行的屏障只保证当前文件已经同步，不推进轮转时钟。
        self.stream.active.as_mut().map_or(Ok(()), |part| part.file.flush(&self.dir))
    }

    pub fn finish(&mut self) -> io::Result<()> {
        // 即使关闭了文本轮转，也要检查旧 ZIP 的保留上限。
        locked(&self.dir, || {
            self.stream.close_part(&self.dir)?;
            maintenance::maintain(&self.dir, self.stream.policy, (0, 0))
        })
    }
}

impl Stream {
    fn part_mut(&mut self) -> &mut Part {
        self.active.as_mut().expect("写入前已打开当前卷")
    }

    fn open_part(&mut self, dir: &File) -> io::Result<()> {
        // 先预留文件名额；已打开的其他会话不会因新会话启动被淘汰。
        maintenance::maintain(dir, self.policy, (1, 0))?;
        let name = if self.number == 0 { format!("{}.log", self.stem) } else { format!("{}-{:010}.log", self.stem, self.number) };
        let file = LogFile::create_part(dir, &name)?;
        self.active = Some(Part { file, opened: Instant::now() });
        Ok(())
    }

    // 同步失败保留写者和锁；同步成功后才把关闭的卷交给保留策略。
    fn close_part(&mut self, dir: &File) -> io::Result<()> {
        let Some(part) = self.active.as_mut() else {
            return Ok(());
        };
        part.file.flush(dir)?;
        self.active = None;
        Ok(())
    }

    fn rotate(&mut self, dir: &File) -> io::Result<()> {
        let next = self.number.checked_add(1).ok_or_else(full)?;
        self.close_part(dir)?;
        // 开启失败时保留新卷号；下一个批次重试，不复用已经关闭的卷。
        self.number = next;
        self.open_part(dir)
    }

    fn write_parts(&mut self, dir: &File, mut bytes: &[u8], confirmed: &mut u64) -> io::Result<()> {
        while !bytes.is_empty() {
            let count = self.next_span(dir, bytes)?;
            let (span, tail) = bytes.split_at(count);
            // 文件数只在创建卷时变化；总容量约束则需在写入前重新盘点。
            if self.policy.max_total_bytes() != 0 {
                maintenance::prune(dir, self.policy, (0, count as u64))?;
            }
            self.append_span(dir, span)?;
            *confirmed += span.iter().filter(|&&byte| byte == b'\n').count() as u64;
            bytes = tail;
        }
        Ok(())
    }

    fn next_span(&mut self, dir: &File, bytes: &[u8]) -> io::Result<usize> {
        // 先检查会话剩余字节，已达到会话限额时不创建空卷。
        let current = prefix(bytes, room(self.policy.max_session_bytes(), self.bytes));
        if current == 0 {
            return Err(full());
        }
        if self.active.is_none() {
            self.open_part(dir)?;
        }
        let part = self.active.as_ref().expect("当前卷已打开");
        // 单卷不可能大于总量；总量低于单卷上限时也可以靠轮转换卷。
        let file_room = room(self.policy.max_file_bytes(), part.file.complete);
        let total_room = room(self.policy.max_total_bytes(), part.file.complete);
        let count = prefix(&bytes[..current], file_room.min(total_room));
        let interval = self.policy.max_file_age();
        let past_due = !interval.is_zero() && part.opened.elapsed() >= interval;
        if part.file.complete != 0 && (past_due || count == 0) {
            self.rotate(dir)?;
            let room = room(self.policy.max_file_bytes(), 0).min(room(self.policy.max_total_bytes(), 0));
            return nonempty(prefix(&bytes[..current], room));
        }
        nonempty(count)
    }

    fn append_span(&mut self, dir: &File, bytes: &[u8]) -> io::Result<()> {
        let file = &mut self.part_mut().file;
        let before = file.complete;
        let result = write_sync(file, dir, bytes);
        // 短写仍保留设备已接收的完整行，这些字节也计入会话总量。
        let written = file.complete - before;
        self.bytes += written;
        result
    }
}

fn write_sync(file: &mut LogFile, dir: &File, bytes: &[u8]) -> io::Result<()> {
    let result = file.append_batch(dir, bytes);
    // 写入失败也同步已完成的部分；不重放可能已经落盘的行。
    result.and(file.flush(dir))
}

fn room(limit: u64, written: u64) -> u64 {
    if limit == 0 { u64::MAX } else { limit.saturating_sub(written) }
}

fn nonempty(count: usize) -> io::Result<usize> {
    if count == 0 {
        return Err(full());
    }
    Ok(count)
}

fn prefix(bytes: &[u8], limit: u64) -> usize {
    if limit >= bytes.len() as u64 {
        return bytes.len();
    }
    // 从允许的字节范围向回找换行，不截断 UTF-8 记录。
    bytes[..limit as usize].iter().rposition(|&byte| byte == b'\n').map_or(0, |end| end + 1)
}

fn locked(dir: &File, operation: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    dir.lock()?;
    let result = operation();
    // 在同一会话内反复使用目录句柄，每次持锁范围都必须显式结束。
    result.and(dir.unlock())
}

fn full() -> io::Error {
    io::Error::new(io::ErrorKind::QuotaExceeded, "日志卷或会话达到存储限额")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    fn fixture(policy: StoragePolicy) -> io::Result<(tempfile::TempDir, Session)> {
        let root = tempfile::tempdir()?;
        let session = Session::begin(File::open(root.path())?, &Uuid::new_v4().to_string(), policy)?;
        Ok((root, session))
    }

    fn assert_part(path: std::path::PathBuf, expected: &[u8]) -> io::Result<()> {
        // 按原始文件字节比较，编码或换行变动也会让检查失败。
        let contents = fs::read(path)?;
        assert_eq!(contents, expected);
        Ok(())
    }

    #[test]
    fn size_and_time_rotate_at_line_boundaries() -> io::Result<()> {
        let policy = StoragePolicy { max_file_mib: 1, max_file_age_seconds: 10, ..Default::default() };
        let (root, mut session) = fixture(policy)?;
        // 留两个字节给下一行，使跨卷批次同时覆盖旧卷和新卷。
        let line = format!("{}\n", "x".repeat(policy.max_file_bytes() as usize - 3));
        let record = session.append_records(line.as_bytes(), 1);
        record.1?;
        let split = session.append_records(b"a\nlonger\n", 2);
        split.1?;
        assert_eq!(split.0, 2);
        session.stream.part_mut().opened -= policy.max_file_age();
        session.append_records(b"time\n", 1).1?;
        session.finish()?;
        let stem = &session.stream.stem;
        assert_eq!(fs::read_to_string(root.path().join(format!("{stem}.log")))?, line + "a\n");
        assert_part(root.path().join(format!("{stem}-0000000001.log")), b"longer\n")?;
        assert_part(root.path().join(format!("{stem}-0000000002.log")), b"time\n")?;
        Ok(())
    }

    #[test]
    fn session_cap_cannot_be_evaded_by_rotation() -> io::Result<()> {
        let policy = StoragePolicy { max_session_mib: 1, max_file_age_seconds: 10, ..Default::default() };
        let (root, mut session) = fixture(policy)?;
        let mut line = vec![b'x'; policy.max_session_bytes() as usize - 2];
        *line.last_mut().expect("限额包含字节") = b'\n';
        session.append_records(&line, 1).1?;
        session.stream.part_mut().opened -= policy.max_file_age();
        // 旧卷还未到单卷限额，轮转也不能让整个会话超限。
        let (confirmed, result) = session.append_records(b"y\nz\n", 2);
        assert_eq!(confirmed, 1);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::QuotaExceeded);
        session.finish()?;
        let next = root.path().join(format!("{}-0000000001.log", session.stream.stem));
        assert_part(next, b"y\n")
    }
}
