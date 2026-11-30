//! 定长中央目录只接受写者生成的 ZIP32 格式；历史不会解包到磁盘。

use super::{
    archive::{decoded_window, invalid},
    history_lines, log_stem, maintenance, private_file, valid_session,
};
use crate::server::filesystem::{FileMark, descriptor, leaf_mark};
use flate2::{CrcReader, bufread::DeflateDecoder};
use std::{
    ffi::OsStr,
    fs::{File, FileTimes},
    io::{self, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::FileExt,
    time::SystemTime,
};
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

pub(super) const MEMBER_COUNT: usize = 10;
// 读取端在分配窗口和解压前检查每个成员的声明尺寸。
pub(super) const MAX_MEMBER_BYTES: u64 = 64 * 1024 * 1024;
// 不可压缩的 DEFLATE 正文可比原件稍大；多留 1 MiB 给编码开销。
const MAX_ENCODED_BYTES: u64 = MAX_MEMBER_BYTES + 1024 * 1024;
const MAX_NAME_BYTES: usize = "2026-11-27-[01234567-89ab-4def-8123-456789abcdef]-0000000001.log".len();
const LOCAL_HEADER: usize = 30;
const CENTRAL_HEADER: usize = 46;
// 不接受额外字段，只为十个固定头和各自的规范名称保留空间。
const MAX_DIRECTORY_BYTES: usize = MEMBER_COUNT * (CENTRAL_HEADER + MAX_NAME_BYTES);

pub(super) struct Source {
    pub name: String,
    pub file: File,
    pub mark: FileMark,
}

pub(super) fn is_name(name: &str) -> bool {
    name.strip_prefix("logs-[").and_then(|name| name.strip_suffix("].zip")).is_some_and(valid_session)
}

fn is_member(name: &str) -> bool {
    name.ends_with(".log") && log_stem(name).is_some()
}

// 只发布满批归档；失败时不把已读过的原件当作已归档。
pub(super) fn publish(dir: &File, sources: &[Source], reserve: impl FnOnce(u64) -> io::Result<()>) -> io::Result<()> {
    if sources.len() != MEMBER_COUNT || sources.iter().any(|source| !is_member(&source.name)) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // 调用方按目录锁串行维护，且所有原件均持独占锁、文件游标在开头。
    let directory = descriptor(dir);
    let mut stage = tempfile::Builder::new().prefix(".ssmt4-log-").tempfile_in(&directory)?;
    let newest = encode_sources(stage.as_file_mut(), sources)?;
    stage.as_file().set_times(FileTimes::new().set_modified(newest))?;
    stage.as_file().sync_all()?;
    // 容量判断使用完整归档的字节数；失败时暂存文件自动丢弃，原件不动。
    reserve(stage.as_file().metadata()?.len())?;
    commit_archive(dir, &directory, stage)?;
    // 已验证发布的是原始暂存 inode，才允许删除锁定的文本卷。
    for source in sources {
        if !maintenance::remove_verified(dir, &source.name, &source.mark)? {
            return Err(changed());
        }
    }
    Ok(())
}

fn commit_archive(dir: &File, directory: &std::path::Path, stage: tempfile::NamedTempFile) -> io::Result<()> {
    let expected = FileMark::capture(stage.as_file())?;
    let name = format!("logs-[{}].zip", Uuid::new_v4());
    // 不覆盖同名归档；目录项持久化之前不能删除原件。
    stage.persist_noclobber(directory.join(&name)).map_err(|failure| failure.error)?;
    dir.sync_all()?;
    if !leaf_mark(dir, OsStr::new(&name))?.is_some_and(|mark| expected.after_rename(&mark)) {
        return Err(changed());
    }
    Ok(())
}

fn encode_sources(stage: &mut File, sources: &[Source]) -> io::Result<SystemTime> {
    let mut zip = ZipWriter::new(stage);
    // 固定为普通 DEFLATE，不产生读取端拒绝的加密或额外布局。
    let options =
        SimpleFileOptions::default().compression_method(CompressionMethod::Deflated).compression_level(Some(1)).unix_permissions(0o600);
    let mut newest = None::<SystemTime>;
    for source in sources {
        let modified = append_source(&mut zip, source, options)?;
        newest = Some(newest.map_or(modified, |time| time.max(modified)));
    }
    // 中央目录只有关闭写者后才完整，不能提交未收尾的归档。
    zip.finish()?;
    newest.ok_or_else(changed)
}

fn append_source(zip: &mut ZipWriter<&mut File>, source: &Source, options: SimpleFileOptions) -> io::Result<SystemTime> {
    let meta = source.file.metadata()?;
    if !private_file(&meta) || meta.len() > MAX_MEMBER_BYTES {
        return Err(changed());
    }
    // 沿用逻辑名；多读一字节捕捉增长，并复核读前锁定的原件。
    zip.start_file(&source.name, options)?;
    let copied = io::copy(&mut (&source.file).take(meta.len() + 1), zip)?;
    if copied != meta.len() || FileMark::capture(&source.file)? != source.mark {
        return Err(changed());
    }
    meta.modified()
}

fn changed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "归档期间日志文件发生变化")
}

// 仅保存定位和验证正文所需的信息，不将中央目录带到解码阶段。
#[derive(Clone, Copy, Default)]
struct Data {
    offset: u64,
    encoded: u64,
    length: u64,
    crc: u32,
}

#[derive(Clone, Copy, Default)]
struct Entry<'a> {
    name: &'a str,
    data: Data,
}

pub(super) fn members(file: &File, length: u64) -> io::Result<Vec<String>> {
    index(file, length, |entries| entries.into_iter().map(|entry| entry.name.to_owned()).collect())
}

// 复制偏移和长度，把同一个打开的文件交给稍后的解码。
pub(super) fn locate(file: File, length: u64, name: &str) -> io::Result<Option<MemberFile>> {
    let data = index(&file, length, |entries| entries.into_iter().find(|entry| entry.name == name).map(|entry| entry.data))?;
    Ok(data.map(|data| MemberFile { file, data }))
}

pub(super) struct MemberFile {
    file: File,
    data: Data,
}

impl MemberFile {
    pub(super) fn tail(mut self) -> io::Result<Vec<String>> {
        // 限制源流只读当前成员，避免正文损坏时消耗后续分片。
        self.file.seek(SeekFrom::Start(self.data.offset))?;
        let compressed = BufReader::new(self.file.take(self.data.encoded));
        let mut decoder = CrcReader::new(DeflateDecoder::new(compressed));
        let (rows, truncated) = decoded_window(&mut decoder, self.data.length)?;
        // 正文解码到尾后校验 CRC，并且拒绝压缩流末尾的多余字节。
        if decoder.crc().sum() != self.data.crc || decoder.get_ref().total_in() != self.data.encoded {
            return Err(invalid());
        }
        history_lines(&rows, truncated)
    }
}

fn index<T>(file: &File, length: u64, select: impl FnOnce([Entry<'_>; MEMBER_COUNT]) -> T) -> io::Result<T> {
    // 通用 ZIP 阅读器会倒扫正文并按第三方目录头分配内存；这里只读固定尾和最多约 1 KiB 目录。
    let (start, size) = footer(file, length)?;
    let mut buf = [0; MAX_DIRECTORY_BYTES];
    file.read_exact_at(&mut buf[..size], start)?;
    let (mut entries, mut bytes, mut offset) = ([Entry::default(); MEMBER_COUNT], &buf[..size], 0);
    for i in 0..MEMBER_COUNT {
        let (entry, header, rest) = parse_entry(bytes, offset)?;
        let end = entry.data.offset + entry.data.encoded;
        if end > start {
            return Err(invalid());
        }
        // 重复名字会使逻辑分片定位产生歧义。
        let duplicate = entries[..i].iter().any(|prior| prior.name == entry.name);
        if duplicate {
            return Err(invalid());
        }
        check_local(file, offset, (header, entry.name))?;
        (entries[i], bytes, offset) = (entry, rest, end);
    }
    // 最后一个成员必须贴着中央目录，目录本身也不能有未解析的数据。
    if !bytes.is_empty() || offset != start {
        return Err(invalid());
    }
    Ok(select(entries))
}

fn footer(file: &File, length: u64) -> io::Result<(u64, usize)> {
    let mut footer = [0; 22];
    let end = length.checked_sub(footer.len() as u64).ok_or_else(invalid)?;
    file.read_exact_at(&mut footer, end)?;
    let size = le32(&footer[12..16]) as usize;
    let start = u64::from(le32(&footer[16..20]));
    // 不支持分盘、ZIP64、注释及附加数据；写者固定为十个成员。
    if &footer[..8] != b"PK\x05\x06\0\0\0\0"
        || le16(&footer[8..10]) as usize != MEMBER_COUNT
        || footer[8..10] != footer[10..12]
        || footer[20..] != [0; 2]
        || size > MAX_DIRECTORY_BYTES
        || start + size as u64 != end
    {
        return Err(invalid());
    }
    Ok((start, size))
}

fn parse_entry(bytes: &[u8], offset: u64) -> io::Result<(Entry<'_>, &[u8], &[u8])> {
    let (header, rest) = bytes.split_at_checked(CENTRAL_HEADER).ok_or_else(invalid)?;
    let (name, rest) = rest.split_at_checked(le16(&header[28..30]) as usize).ok_or_else(invalid)?;
    let name = str::from_utf8(name).map_err(|_| invalid())?;
    let data = Data {
        offset: offset + (LOCAL_HEADER + name.len()) as u64,
        encoded: le32(&header[20..24]).into(),
        length: le32(&header[24..28]).into(),
        crc: le32(&header[16..20]),
    };
    if !central_layout(header, offset) || !is_member(name) {
        return Err(invalid());
    }
    // 在接触正文前同时限制压缩和解压两个方向的字节数。
    if data.length > MAX_MEMBER_BYTES || !(2..=MAX_ENCODED_BYTES).contains(&data.encoded) {
        return Err(invalid());
    }
    Ok((Entry { name, data }, header, rest))
}

fn central_layout(header: &[u8], offset: u64) -> bool {
    // 排除非普通文件、额外字段、分盘、加密和数据描述符。
    &header[..4] == b"PK\x01\x02"
        && header[30..36] == [0; 6]
        && le16(&header[8..10]) & !0x0806 == 0
        && le16(&header[10..12]) == 8
        && (le32(&header[38..42]) >> 16) & libc::S_IFMT == libc::S_IFREG
        && u64::from(le32(&header[42..46])) == offset
}

fn check_local(file: &File, offset: u64, (central, name): (&[u8], &str)) -> io::Result<()> {
    // 规范成员名的最大长度已由中央目录校验，读取本地头无需堆分配。
    let mut header = [0; LOCAL_HEADER + MAX_NAME_BYTES];
    let header = &mut header[..LOCAL_HEADER + name.len()];
    file.read_exact_at(header, offset)?;
    // 名称、压缩算法、长度及 CRC 在两个头中必须一致。
    if &header[..4] != b"PK\x03\x04"
        || header[6..28] != central[8..30]
        || header[28..30] != [0; 2]
        || &header[LOCAL_HEADER..] != name.as_bytes()
    {
        return Err(invalid());
    }
    Ok(())
}

// 字段偏移始终取自已验证长度的固定 ZIP32 头。
fn le16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes.try_into().unwrap())
}
fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}
