//! 经冻结计划和逐卷摘要验明的游戏介质，只能解码到调用方持有的全新私有目录。

mod blocks;
mod body;
mod ffi;
mod input;
mod parts;
mod patcher_pak;
mod rar;
mod rar_header;
#[cfg(test)]
mod tests;
mod tree;
mod zip;

use super::{
    manifest::ArchiveFormat,
    progress::{Meter, Report},
};
use crate::server::game_install::progress::Stage;
pub(super) use blocks::{Target as BlockTarget, WrittenFiles, assemble_one as assemble_block_file, expand as expand_blocks};
use body::Output;
use ffi::{Api, Reader, Utf8Locale};
use input::Input;
use parts::Parts;
pub(super) use patcher_pak::extract as extract_patcher_pak;
use std::{fmt, fs::File, io};

const LIMIT: usize = 1_000_000;

/// 部署方按 parts 顺序提供已通过清单 SHA-256 的同一批 FD；name 仅用于错误展示。
pub(crate) struct Volume {
    pub file: File,
    pub length: u64,
    pub name: String,
}

/// 所有安装选项来自同一份冻结计划，不由压缩包内容或卷名猜测。
pub(crate) struct Spec<'a> {
    pub root: &'a str,
    pub format: &'a ArchiveFormat,
    pub unpacked_bytes: u64,
}

fn invalid(message: impl fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

// 每次解包仍核对 FD 类型和长度；加载冻结证明与解包开始可能不在同一时间。
fn boundaries(parts: &[Volume]) -> io::Result<Vec<u64>> {
    if parts.is_empty() {
        return Err(invalid("清单没有归档卷"));
    }
    let mut total = 0u64;
    // 保存各卷的累计结束位置，寻址时按文件描述符顺序定位。
    parts
        .iter()
        .map(|part| {
            let meta = part.file.metadata()?;
            if !meta.is_file() || meta.len() != part.length || part.length == 0 {
                return Err(invalid(format!("归档卷类型或长度异常：{}", part.name)));
            }
            // 回调的 seek ABI 使用有符号 64 位；不能把溢出的长度截断后交给解码器。
            total = total.checked_add(part.length).filter(|&n| n <= i64::MAX as u64).ok_or_else(|| invalid("归档总长度溢出"))?;
            Ok(total)
        })
        .collect()
}

// 只有 tar 可以套压缩过滤器；ZIP/7z 的方法由相应容器解码器检查。
#[derive(PartialEq)]
enum Filter {
    None,
    Gzip,
    Xz,
    Zstd,
}

// code 是 libarchive 稳定的格式族标识，tar 的具体方言由低 16 位区分。
struct Codec {
    code: i32,
    entries: Option<usize>,
    filter: Filter,
    exact: bool,
}

impl Codec {
    fn inspect(format: &ArchiveFormat, stream: &Parts<'_>, parts: &[Volume]) -> io::Result<Self> {
        // 格式取自冻结计划；这里只核验各格式特有的头部和分卷边界。
        let mut spec = Self { code: 0, entries: None, filter: Filter::None, exact: true };
        spec.code = match format {
            ArchiveFormat::Zip => {
                spec.entries = Some(zip::validate(stream)?);
                0x50000
            }
            ArchiveFormat::SevenZip => {
                check_seven_zip(stream)?;
                0xe0000
            }
            ArchiveFormat::Rar5 => {
                spec.entries = Some(check_native_volumes(parts)?);
                0x100000
            }
            ArchiveFormat::Tar => {
                // 字节分片仅为可寻址 ZIP/7z 提供，不能逐卷独立解码 tar。
                if parts.len() != 1 {
                    return Err(invalid("tar 不支持分卷"));
                }
                spec.filter = tar_filter(stream)?;
                0x30000
            }
        };
        Ok(spec)
    }

    fn enable(&self, reader: &Reader<'_>) -> io::Result<()> {
        let api = reader.api;
        // 只注册经过预检的一种格式；损坏介质不能落入另一种解析器。
        let format = match self.code {
            0x50000 => api.archive_read_support_format_zip_seekable,
            0xe0000 => api.archive_read_support_format_7zip,
            0x100000 => api.archive_read_support_format_rar5,
            _ => api.archive_read_support_format_tar,
        };
        reader.enable(format)?;
        self.enable_filters(reader)
    }

    fn enable_filters(&self, reader: &Reader<'_>) -> io::Result<()> {
        if self.code != 0x30000 {
            return Ok(());
        }
        let api = reader.api;
        match self.filter {
            Filter::Xz => reader.enable(api.archive_read_support_filter_xz)?,
            Filter::Zstd => reader.enable(api.archive_read_support_filter_zstd)?,
            _ => (),
        }
        // 必须读到过滤器 EOF，才能发现尾部截断、压缩校验失败或拼接的非法旁支。
        reader.check(unsafe { (api.archive_read_set_options)(reader.raw, c"tar:read_concatenated_archives".as_ptr()) })
    }

    // 输入回调只能用于当前仍持有的私有卷；原生 RAR5 必须走 libarchive 换卷。
    unsafe fn begin(&self, reader: &Reader<'_>, source: Option<&mut Input<'_>>, parts: &[Volume]) -> io::Result<()> {
        self.enable(reader)?;
        match source {
            Some(source) => unsafe { reader.stream(source, self.code != 0x30000) },
            None => reader.rar_volumes(parts),
        }
    }

    fn filter_count(&self) -> i32 {
        // libarchive 把原始输入层也计入；gzip 已在 Rust 回调中解码。
        if matches!(self.filter, Filter::Xz | Filter::Zstd) { 2 } else { 1 }
    }

    fn finish(&self, reader: &Reader<'_>, counts: (usize, u64)) -> io::Result<()> {
        // EOF 后才有全包加密状态；只有总数、总量和结束记录都一致才能让上层发布。
        let api = reader.api;
        if unsafe { (api.archive_read_has_encrypted_entries)(reader.raw) } > 0 {
            return Err(invalid("不支持加密介质"));
        }
        check_count(self, counts.0, counts.1)?;
        if self.code == 0x30000 {
            finish_tar(reader)?;
        }
        reader.enable(api.archive_read_close)
    }

    fn entry_limit(&self) -> usize {
        if self.exact { LIMIT } else { 16_384 }
    }
}

fn check_native_volumes(parts: &[Volume]) -> io::Result<usize> {
    let mut total = 0usize;
    for (i, part) in parts.iter().enumerate() {
        let entries = rar::validate(part, i, parts.len()).map_err(|e| invalid(format!("检查卷 {}：{e}", part.name)))?;
        // 只统计每个逻辑成员的起始段，卷间续段由原生解码器合并。
        total = total.checked_add(entries).filter(|&n| n <= LIMIT).ok_or_else(|| invalid("RAR5 条目超限"))?;
    }
    Ok(total)
}

fn tar_filter(parts: &Parts<'_>) -> io::Result<Filter> {
    let mut magic = [0; 6];
    parts.at(0, &mut magic)?;
    if magic.starts_with(b"\x1f\x8b") {
        return Ok(Filter::Gzip);
    }
    if magic == *b"\xfd7zXZ\0" {
        return Ok(Filter::Xz);
    }
    // Zstandard 允许压缩数据之前存在可跳过的帧，签名最后四位是应用编号。
    let value = u32::from_le_bytes(magic[..4].try_into().unwrap());
    Ok(if value == 0xfd2fb528 || value & !15 == 0x184d2a50 { Filter::Zstd } else { Filter::None })
}

// 7z 结束头偏移从签名头的末尾开始计。缺尾卷与多余卷均破坏此等式。
fn check_seven_zip(parts: &Parts<'_>) -> io::Result<()> {
    let mut head = [0; 32];
    parts.at(0, &mut head)?;
    let offset = u64::from_le_bytes(head[12..20].try_into().unwrap());
    let size = u64::from_le_bytes(head[20..28].try_into().unwrap());
    if !head.starts_with(b"7z\xbc\xaf\x27\x1c") || offset.checked_add(32).and_then(|n| n.checked_add(size)) != Some(parts.length) {
        return Err(invalid("7z 签名或分卷总长度与结束头不符"));
    }
    Ok(())
}

fn finish_tar(reader: &Reader<'_>) -> io::Result<()> {
    // libarchive 也接受「刚好在头边界 EOF」的不完整 tar；要求结尾至少两个空记录。
    let end = unsafe { (reader.api.archive_filter_bytes)(reader.raw, 0) };
    let start = unsafe { (reader.api.archive_read_header_position)(reader.raw) };
    if end.checked_sub(start).is_none_or(|padding| padding < 1024) {
        return Err(invalid("tar 缺少结束块"));
    }
    Ok(())
}

fn check_count(codec: &Codec, count: usize, remaining: u64) -> io::Result<()> {
    // ZIP 中央目录和 RAR 卷头的预读计数，都应与解码器实际交付的条目一致。
    // tar 和 7z 也必须刚好用完声明的逻辑字节数。
    if codec.entries.is_some_and(|n| n != count) || (codec.exact && remaining != 0) {
        return Err(invalid("解包数量或总字节与声明不符"));
    }
    Ok(())
}

fn extract_entries(reader: &Reader<'_>, codec: &Codec, output: &mut Output<'_>) -> io::Result<()> {
    let api = reader.api;
    // 限定 tar 套一层压缩，拒绝对高倍多层嵌套的过滤器链进行正文解码。
    if unsafe { (api.archive_filter_count)(reader.raw) } != codec.filter_count() {
        return Err(invalid("不支持嵌套归档过滤器"));
    }
    let mut count = 0;
    while let Some(entry) = reader.next_entry()? {
        // 流式格式没有可信的预读计数，逐条拦住超过上限的输入。
        count += 1;
        if count > codec.entry_limit() {
            return Err(invalid("解包条目超过允许上限"));
        }
        if unsafe { (api.archive_format)(reader.raw) } & 0xff0000 != codec.code {
            return Err(invalid("实际归档格式不符"));
        }
        output.append(reader, entry)?;
    }
    codec.finish(reader, (count, output.remaining))?;
    output.meter.flush();
    Ok(())
}

/// 失败保留介质和解包现场，不在解码器里清理目录或发布成品。root 是归档内配置的包装目录。
pub(crate) fn extract(parts: &[Volume], target: &File, (spec, report): (Spec<'_>, Report<'_>)) -> io::Result<()> {
    extract_with_budget(parts, target, (spec, report, true))
}

/// Mod 来源不声明解包总长度，仍使用同一文件类型、路径和解包上限检查。
pub(crate) fn extract_mod(volume: (Volume, ArchiveFormat), target: &File) -> io::Result<()> {
    let (volume, format) = volume;
    let spec = Spec { root: ".", format: &format, unpacked_bytes: 2 * 1024 * 1024 * 1024 };
    extract_with_budget(std::slice::from_ref(&volume), target, (spec, &|_| {}, false))
}

fn extract_with_budget(parts: &[Volume], target: &File, (spec, report, exact): (Spec<'_>, Report<'_>, bool)) -> io::Result<()> {
    let Spec { root, format, unpacked_bytes } = spec;
    let ends = boundaries(parts)?;
    let stream = Parts::new(parts, &ends);
    // 只在介质预检通过后建立目标目录视图并报告解包进度。
    let mut codec = Codec::inspect(format, &stream, parts).map_err(|e| invalid(format!("归档 {}：{e}", parts[0].name)))?;
    codec.exact = exact;
    let meter = Meter::start(report, Stage::Extracting, (codec.entries, Some(unpacked_bytes)));
    let mut output = Output::new(tree::Tree::new(target, root)?, unpacked_bytes, meter);
    let _locale = Utf8Locale::enter()?;
    let api = Api::load()?;
    let native = matches!(format, ArchiveFormat::Rar5);
    // Reader 在 input 之后构造，所有错误路径都先销毁 C 句柄，再释放回调所借缓冲区。
    let mut input = (!native).then(|| Input::new(stream, codec.filter == Filter::Gzip));
    let reader = Reader::new(&api)?;
    let opened = unsafe { codec.begin(&reader, input.as_mut(), parts) };
    let result = opened.and_then(|()| extract_entries(&reader, &codec, &mut output));
    if let Err(error) = result {
        // 诊断使用原始输入层的偏移，对有压缩过滤器的 tar 也能对应介质。
        let offset = unsafe { (api.archive_filter_bytes)(reader.raw, -1) }.max(0) as u64;
        let index = ends.partition_point(|&end| end < offset).min(parts.len() - 1);
        drop(reader);
        // 回调可捕获底层 I/O 错误；优先保留其错误种类和详细原因。
        let cause = input.and_then(|i| i.error).unwrap_or(error);
        return Err(io::Error::new(cause.kind(), format!("解码卷 {}：{cause}", parts[index].name)));
    }
    Ok(())
}
