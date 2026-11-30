//! 只部署普通文件数据和目录。流式写入按逻辑长度计费，稀疏区也不能绕过 unpackedBytes。

use super::{
    Meter,
    ffi::{Handle, Reader},
    invalid,
    tree::Tree,
};
use std::{
    ffi::{CStr, c_void},
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    ptr, slice,
};

struct Member {
    directory: bool,
    declared: Option<u64>,
    sparse: bool,
}

fn directory_type(reader: &Reader<'_>, entry: Handle) -> io::Result<bool> {
    // 文件权限不从头部继承；这里只区分会接收正文的普通文件和目录。
    match unsafe { (reader.api.archive_entry_filetype)(entry) } {
        libc::S_IFDIR => Ok(true),
        libc::S_IFREG => Ok(false),
        _ => Err(invalid("游戏归档不能包含特殊文件")),
    }
}

impl Member {
    fn inspect(reader: &Reader<'_>, entry: Handle) -> io::Result<Self> {
        let api = reader.api;
        // tar 硬链接可能仍标记为普通文件，必须同时检查链接字段，不能只按 mode 分类。
        unsafe {
            if (api.archive_entry_is_encrypted)(entry) != 0 {
                return Err(invalid("不支持加密归档条目"));
            }
            if !(api.archive_entry_hardlink)(entry).is_null() || !(api.archive_entry_symlink)(entry).is_null() {
                return Err(invalid("游戏归档不能包含链接"));
            }
            let directory = directory_type(reader, entry)?;
            // 不能把未知成员长度直接当零；按实际流量扣除剩余空间。
            let declared = if (api.archive_entry_size_is_set)(entry) == 0 {
                None
            } else {
                Some(u64::try_from((api.archive_entry_size)(entry)).map_err(invalid)?)
            };
            // 否则目录记录可以消耗另一个成员的字节预算。
            if directory && declared.unwrap_or(0) != 0 {
                return Err(invalid("目录不能携带正文"));
            }
            Ok(Self { directory, declared, sparse: (api.archive_entry_sparse_count)(entry) > 0 })
        }
    }
}

struct Sink {
    file: Option<File>,
    // 逻辑尾部可包含稀疏区；它和实际写出的字节数各自统计。
    position: u64,
    limit: u64,
}

impl Sink {
    fn block(&mut self, offset: i64, data: &[u8]) -> io::Result<()> {
        let offset = u64::try_from(offset).map_err(invalid)?;
        // 空洞的偏移也计入逻辑文件大小；先检查末尾，再进行任何写入或定位。
        let end =
            offset.checked_add(data.len() as u64).filter(|n| *n <= self.limit).ok_or_else(|| invalid("归档成员超过声明长度或解包总量"))?;
        // 一个成员的解码块依次向前，不能回填甚至覆盖已写入正文。
        if offset < self.position {
            return Err(invalid("归档成员返回重叠的数据区"));
        }
        let Some(file) = &mut self.file else {
            return Err(invalid("目录不能携带正文"));
        };
        if offset != self.position {
            file.seek(SeekFrom::Start(offset))?;
        }
        file.write_all(data)?;
        self.position = end;
        Ok(())
    }

    fn consume(&mut self, reader: &Reader<'_>, meter: &mut Meter<'_>) -> io::Result<()> {
        loop {
            let (mut block, mut size, mut offset): (*const c_void, usize, i64) = (ptr::null(), 0, 0);
            let status = unsafe { (reader.api.archive_read_data_block)(reader.raw, &mut block, &mut size, &mut offset) };
            if status == 1 {
                return Ok(());
            }
            // 允许解码器完成一个无正文块，但最终仍需收到其明确 EOF/CRC 状态。
            reader.check(status)?;
            if size == 0 {
                continue;
            }
            // 先核对指针和长度，只有有效的借用块才可构造 Rust 切片。
            if block.is_null() || size > isize::MAX as usize {
                return Err(invalid("解码器返回无效块"));
            }
            // 缓冲区归 libarchive 所有，在下一次调用前完成写入，不为大文件分配整段内存。
            let previous = self.position;
            self.block(offset, unsafe { slice::from_raw_parts(block.cast(), size) })?;
            // 进度的实际写盘量不把稀疏区当已写数据；逻辑进度包含跳过的字节。
            meter.wrote(size as u64);
            meter.add(0, self.position - previous);
        }
    }

    fn finish(self, member: &Member) -> io::Result<u64> {
        let length = member.declared.unwrap_or(self.position);
        if length == self.position {
            return Ok(length);
        }
        let file = self.file.filter(|_| member.sparse).ok_or_else(|| invalid("归档成员正文被截断"))?;
        // 仅明确标注的稀疏文件允许尾部为空洞；普通条目不可用 set_len 掩盖短读。
        file.set_len(length)?;
        Ok(length)
    }
}

pub(super) struct Output<'a> {
    // 复用一份路径缓冲，不为每个条目分配诊断字符串。
    pub tree: Tree<'a>,
    pub meter: Meter<'a>,
    pub remaining: u64,
    path: String,
}

impl<'a> Output<'a> {
    pub fn new(tree: Tree<'a>, bytes: u64, meter: Meter<'a>) -> Self {
        Self { tree, meter, remaining: bytes, path: String::new() }
    }

    pub fn append(&mut self, reader: &Reader<'_>, entry: Handle) -> io::Result<()> {
        if entry.is_null() {
            return Err(invalid("归档条目缺失"));
        }
        let name = unsafe { (reader.api.archive_entry_pathname_utf8)(entry) };
        if name.is_null() {
            return Err(invalid("归档路径不能表示为 UTF-8"));
        }
        let path = unsafe { CStr::from_ptr(name) }.to_str().map_err(invalid)?;
        // 跨卷解码可能更换内部头部；独立保存当前相对名，只在失败时格式化诊断。
        self.path.clear();
        self.path.push_str(path);
        self.extract_body(reader, entry).map_err(|e| io::Error::new(e.kind(), format!("解包 {}：{e}", self.path.escape_debug())))
    }

    fn extract_body(&mut self, reader: &Reader<'_>, entry: Handle) -> io::Result<()> {
        let member = Member::inspect(reader, entry)?;
        let limit = member.declared.unwrap_or(self.remaining);
        if limit > self.remaining {
            return Err(invalid("条目超过剩余解包预算"));
        }
        // 验证类型和上界后才允许在候选目录创建成员。
        let file = self.tree.destination(&self.path, member.directory)?;
        let mut sink = Sink { file, position: 0, limit };
        sink.consume(reader, &mut self.meter)?;
        // 尾部稀疏区须在 set_len 成功后才可计入实际完成量。
        let position = sink.position;
        let length = sink.finish(&member)?;
        self.meter.add(1, length - position);
        self.remaining -= length;
        Ok(())
    }
}
