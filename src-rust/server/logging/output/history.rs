//! 历史把普通文件、旧 gzip 和 ZIP 中的成员映射到同一组分片名。

use super::{archive, bundle, log_stem, managed, open_private, plain_name, private_metadata};
use crate::server::{
    filesystem::{descriptor, open_fixed_logs_dir},
    logging::controls,
};
use rustix::fs::{FlockOperation, flock};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

// 每个字节即使在 JSON 中转义成六字节，历史回复仍低于协议的 1 MiB。
pub(super) const WINDOW_BYTES: usize = 128 * 1024;
// 历史只返回最近的完整行；实时查看不依赖读盘。
pub(super) const WINDOW_LINES: usize = 1024;
// 大目录分批淘汰旧分片，列表占用的内存不随目录总文件数增长。
const NAME_LIMIT: usize = 8192;

type HistoryRecord = (SystemTime, String);

pub(in crate::server::logging) fn log_files() -> io::Result<Vec<String>> {
    let Some(dir) = unless_missing(open_fixed_logs_dir(false))? else {
        return Ok(Vec::new());
    };
    // 枚举期间保持共享锁，避免把归档发布和移除原件拆成两个快照。
    flock(&dir, FlockOperation::LockShared)?;
    list(&dir)
}

pub(super) fn list(dir: &File) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    let path = descriptor(dir);
    for entry in fs::read_dir(&path)? {
        collect_entry((dir, &path), entry?, &mut files)?;
        if files.len() >= 2 * NAME_LIMIT {
            compact_history(&mut files);
        }
    }
    compact_history(&mut files);
    files.sort_unstable_by(newest_first);
    Ok(files.into_iter().map(|(_, name)| name).collect())
}

fn collect_entry((dir, path): (&File, &Path), entry: fs::DirEntry, files: &mut Vec<HistoryRecord>) -> io::Result<()> {
    let Some((name, meta)) = managed(entry)? else {
        return Ok(());
    };
    if bundle::is_name(&name) { collect_bundle((dir, path), &name, files) } else { collect_single(path, (name, meta), files) }
}

fn collect_single(path: &Path, (name, meta): (String, Metadata), files: &mut Vec<HistoryRecord>) -> io::Result<()> {
    let gzip = name.ends_with(".gz");
    // 尚未删除的原件优先于 gzip，不能为同一分片显示两个名字。
    if gzip && has_history_file(path, plain_name(&name))? {
        return Ok(());
    }
    // 旧 gzip 沿用原件的修改时间，不能按归档的创建时间重排。
    let time = if gzip { meta.modified() } else { meta.created().or_else(|_| meta.modified()) };
    files.push((time.unwrap_or(UNIX_EPOCH), name));
    Ok(())
}

fn collect_bundle((dir, path): (&File, &Path), name: &str, files: &mut Vec<HistoryRecord>) -> io::Result<()> {
    let Ok((file, meta)) = open_private(dir, name) else {
        return Ok(());
    };
    // 损坏归档不阻塞其他历史；列举时只验证索引和本地头，不解压正文。
    let Ok(members) = bundle::members(&file, meta.len()) else {
        return Ok(());
    };
    let modified = meta.modified().unwrap_or(UNIX_EPOCH);
    for member in members {
        // 任一可读的独立目录项都优先于 ZIP 成员。
        if !has_history_file(path, &member)? && !has_history_file(path, &format!("{member}.gz"))? {
            files.push((modified, member));
        }
    }
    Ok(())
}

fn compact_history(files: &mut Vec<HistoryRecord>) {
    // 崩溃后同一原件可能进入多个 ZIP；截断前先保留每个名字最新的副本。
    files.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));
    files.dedup_by(|a, b| a.1 == b.1);
    if files.len() > NAME_LIMIT {
        // 中间批次只找截断点，最终列表才按展示顺序排序。
        files.select_nth_unstable_by(NAME_LIMIT, newest_first);
        files.truncate(NAME_LIMIT);
    }
}

// 日期优先；普通文件仍按创建时刻排序，平局时无后缀的逻辑名使轮转号递减。
pub(super) fn newest_first((a_time, a): &HistoryRecord, (b_time, b): &HistoryRecord) -> std::cmp::Ordering {
    b[..10].cmp(&a[..10]).then_with(|| b_time.cmp(a_time)).then_with(|| history_key(b).cmp(history_key(a)))
}

fn history_key(name: &str) -> &str {
    let plain = plain_name(name);
    &plain[..plain.len() - ".log".len()]
}

fn has_history_file(dir: &Path, name: &str) -> io::Result<bool> {
    // 只比较已通过权限检查的目录项；符号链接不能遮住真正的归档成员。
    Ok(private_metadata(fs::symlink_metadata(dir.join(name)))?.is_some())
}

pub(in crate::server::logging) fn log_file(name: &str) -> io::Result<Vec<String>> {
    check_name(name)?;
    let chosen = {
        let dir = open_fixed_logs_dir(false)?;
        // 固定读取对象后释放目录锁；大分片的解压不阻塞日志写者。
        flock(&dir, FlockOperation::LockShared)?;
        locate_history(&dir, name)?
    };
    chosen.tail()
}

#[cfg(test)]
pub(super) fn read_in(dir: &File, name: &str) -> io::Result<Vec<String>> {
    check_name(name)?;
    locate_history(dir, name)?.tail()
}

fn check_name(name: &str) -> io::Result<()> {
    log_stem(name).map(|_| ()).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "不是规范的历史分片名"))
}

enum History {
    Plain(File, u64),
    Gzip(File, u64),
    Zip(bundle::MemberFile),
}

impl History {
    fn tail(self) -> io::Result<Vec<String>> {
        match self {
            Self::Plain(mut file, len) => read_tail(&mut file, len),
            Self::Gzip(file, len) => archive::tail(file, len),
            Self::Zip(member) => member.tail(),
        }
    }
}

fn locate_history(dir: &File, name: &str) -> io::Result<History> {
    let plain = plain_name(name);
    if let Some((file, meta)) = unless_missing(open_private(dir, plain))? {
        return Ok(History::Plain(file, meta.len()));
    }
    // 轮转前的下拉选项和旧 gzip 选项继续指向同一个逻辑分片。
    let fallback;
    let gzip = if plain == name {
        fallback = format!("{plain}.gz");
        &fallback
    } else {
        name
    };
    if let Some((file, meta)) = unless_missing(open_private(dir, gzip))? {
        return Ok(History::Gzip(file, meta.len()));
    }
    locate_bundle(dir, plain).map(History::Zip)
}

fn unless_missing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    // 只有不存在才尝试下一种存放方式；权限和 I/O 错误必须返回给调用方。
    match result {
        Ok(entry) => Ok(Some(entry)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn locate_bundle(dir: &File, member: &str) -> io::Result<bundle::MemberFile> {
    let mut best = None::<(HistoryRecord, bundle::MemberFile)>;
    for entry in fs::read_dir(descriptor(dir))? {
        let Some((key, file, len)) = bundle_candidate(dir, entry?) else {
            continue;
        };
        let newer = best.as_ref().is_none_or(|(prior, _)| key > *prior);
        if !newer {
            continue;
        }
        if let Ok(Some(found)) = bundle::locate(file, len, member) {
            best = Some((key, found));
        }
    }
    best.map(|(_, file)| file).ok_or_else(|| io::ErrorKind::NotFound.into())
}

fn bundle_candidate(dir: &File, entry: fs::DirEntry) -> Option<(HistoryRecord, File, u64)> {
    let name = entry.file_name().into_string().ok()?;
    if !bundle::is_name(&name) {
        return None;
    }
    // 归档不可用时继续搜索；归档名打破时间平局，使结果与枚举次序无关。
    let (file, meta) = open_private(dir, &name).ok()?;
    Some(((meta.modified().unwrap_or(UNIX_EPOCH), name), file, meta.len()))
}

fn read_tail(file: &mut File, length: u64) -> io::Result<Vec<String>> {
    let limit = (WINDOW_BYTES + 1) as u64;
    let start = length.saturating_sub(limit);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(length.min(limit) as usize);
    file.take(limit).read_to_end(&mut bytes)?;
    history_lines(&bytes, start > 0)
}

pub(super) fn history_lines(mut rows: &[u8], truncated: bool) -> io::Result<Vec<String>> {
    if truncated {
        // 多读一个字节；从窗口的第一条换行后开始，不返回截断的 UTF-8 或日志行。
        let Some(first) = rows.iter().position(|&b| b == b'\n') else {
            return Ok(Vec::new());
        };
        rows = &rows[first + 1..];
    }
    // 写者可以同时追加；从末尾跳过尚未以换行提交的记录，只取最近的完整行。
    let mut lines = rows
        .rsplit(|&b| b == b'\n')
        .skip(1)
        .take(WINDOW_LINES)
        .map(|row| {
            let mut line = str::from_utf8(row).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?.to_owned();
            // 旧写者留下的终端指令不能随历史文本进入查看器。
            controls::strip(&mut line);
            Ok(line)
        })
        .collect::<io::Result<Vec<_>>>()?;
    lines.reverse();
    Ok(lines)
}
