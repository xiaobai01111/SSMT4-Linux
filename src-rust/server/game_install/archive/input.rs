//! 输入桥保管 C 解码器借用的缓冲区，沿用已固定的卷 FD 而非外部文件名。

use super::parts::Parts;
use flate2::read::MultiGzDecoder;
use std::{
    ffi::c_void,
    io::{self, Read, Seek, SeekFrom},
};

pub(super) const BLOCK: usize = 64 * 1024;

enum Stream<'a> {
    Plain(Parts<'a>),
    Gzip(Box<MultiGzDecoder<Parts<'a>>>),
}

impl Stream<'_> {
    fn reader(&mut self) -> &mut dyn Read {
        match self {
            Self::Plain(parts) => parts,
            Self::Gzip(gzip) => gzip,
        }
    }
}

pub(super) struct Input<'a> {
    stream: Stream<'a>,
    buffer: Box<[u8]>,
    // 保存原始系统错误，避免 C 回调只返回 -1 丢失卷名/错误种类。
    pub error: Option<io::Error>,
}

impl<'a> Input<'a> {
    pub fn new(reader: Parts<'a>, gzip: bool) -> Self {
        // libarchive 的 gzip 过滤器不核对尾部 CRC/ISIZE，改用已验证尾部的流式解码。
        // 只在解码压缩流时分配 gzip 状态，普通分卷不携带大的解码器对象。
        let stream = if gzip { Stream::Gzip(Box::new(MultiGzDecoder::new(reader))) } else { Stream::Plain(reader) };
        Self { stream, buffer: vec![0; BLOCK].into_boxed_slice(), error: None }
    }

    fn fill(&mut self) -> io::Result<usize> {
        let source = self.stream.reader();
        // EINTR 可在同一游标重试，其他错误须保留给调用方做归档诊断。
        loop {
            let result = source.read(&mut self.buffer);
            if !result.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::Interrupted) {
                return result;
            }
        }
    }

    unsafe fn supply(&mut self, out: *mut *const c_void) -> isize {
        // 缓冲区可被 C 消费到下一次回调为止，游标与缓冲都由同一个 Input 持有。
        match self.fill() {
            Ok(n) => {
                unsafe { *out = self.buffer.as_ptr().cast() };
                n as isize
            }
            Err(e) => {
                self.error = Some(e);
                -1
            }
        }
    }

    fn reposition(&mut self, offset: i64, whence: i32) -> i64 {
        // gzip 解码器没有随机定位能力，只有普通流可以把 seek 转交分卷适配器。
        let Stream::Plain(parts) = &mut self.stream else {
            return -25;
        };
        let pos = match whence {
            libc::SEEK_SET if offset >= 0 => SeekFrom::Start(offset as u64),
            libc::SEEK_CUR => SeekFrom::Current(offset),
            libc::SEEK_END => SeekFrom::End(offset),
            _ => return -25,
        };
        // ARCHIVE_FAILED 表示保留原游标，不能把失败解释为已经移动到零。
        parts.seek(pos).map_or(-25, |n| n as i64)
    }
}

// 两个 C 入口共享同一安全约定：只在当前线程同步回调，Input 活到 archive_read_free 之后。
// 将客户端指针转换集中在 ABI 边界，实际读/定位逻辑只操作借用的 Rust 对象。
macro_rules! callback {
    ($name:ident ($($arg:ident : $ty:ty),*) -> $result:ty => $method:ident) => {
        pub(super) unsafe extern "C" fn $name(_: *mut c_void, data: *mut c_void, $($arg: $ty),*) -> $result {
            unsafe { (&mut *data.cast::<Input<'_>>()).$method($($arg),*) }
        }
    };
}

callback!(read_callback(out: *mut *const c_void) -> isize => supply);
callback!(seek_callback(offset: i64, whence: i32) -> i64 => reposition);
