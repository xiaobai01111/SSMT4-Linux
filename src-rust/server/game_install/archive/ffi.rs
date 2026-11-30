//! 只绑定读取所需的稳定 ABI；不注册所有格式、外部过滤器、密码回调或提取到磁盘的接口。

use super::{Volume, input, invalid};
use libloading::Library;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    io,
    os::fd::AsRawFd,
    ptr,
};

pub(super) type Handle = *mut c_void;
type Status = unsafe extern "C" fn(Handle) -> i32;
type Text = unsafe extern "C" fn(Handle) -> *const c_char;
type Number = unsafe extern "C" fn(Handle) -> i64;
type Callback = unsafe extern "C" fn(Handle, Handle, *mut *const c_void) -> isize;
type Seeker = unsafe extern "C" fn(Handle, Handle, i64, i32) -> i64;

// 函数指针都取自同一个已固定的 so；指针随 Api 存活，绝不传出为静态符号。
macro_rules! bind {
    ($($name:ident : $ty:ty),+ $(,)?) => {
        pub(super) struct Api { _library: Library, $(pub $name: $ty),+ }
        impl Api {
            pub fn load() -> io::Result<Self> {
                let library = unsafe { Library::new("libarchive.so.13") }.map_err(io::Error::other)?;
                unsafe { Ok(Self { $($name: *library.get::<$ty>(stringify!($name)).map_err(io::Error::other)?),+, _library: library }) }
            }
        }
    };
}

bind! {
    archive_read_new: unsafe extern "C" fn() -> Handle,
    archive_read_free: Status,
    archive_read_close: Status,
    // 只注册当前任务声明的格式，签名不匹配时禁止换用另一个容器解析。
    archive_read_support_format_zip_seekable: Status,
    archive_read_support_format_7zip: Status,
    archive_read_support_format_rar5: Status,
    archive_read_support_format_tar: Status,
    archive_read_support_filter_xz: Status,
    archive_read_support_filter_zstd: Status,
    // 字节分片的寻址由宿主提供，不把一个成员的镜像误用为下一卷。
    archive_read_set_seek_callback: unsafe extern "C" fn(Handle, Seeker) -> i32,
    archive_read_set_callback_data: unsafe extern "C" fn(Handle, Handle) -> i32,
    archive_read_set_read_callback: unsafe extern "C" fn(Handle, Callback) -> i32,
    archive_read_open1: Status,
    archive_read_set_options: unsafe extern "C" fn(Handle, *const c_char) -> i32,
    archive_read_open_filenames: unsafe extern "C" fn(Handle, *const *const c_char, usize) -> i32,
    archive_read_next_header: unsafe extern "C" fn(Handle, *mut Handle) -> i32,
    archive_read_data_block: unsafe extern "C" fn(Handle, *mut *const c_void, *mut usize, *mut i64) -> i32,
    // 原始层偏移用于定位卷，解码层偏移用于验证 tar 结束块。
    archive_filter_count: Status,
    archive_filter_bytes: unsafe extern "C" fn(Handle, i32) -> i64,
    archive_read_header_position: Number,
    archive_read_has_encrypted_entries: Status,
    archive_format: Status,
    archive_error_string: Text,
    // 不采用权限、所有者或时间戳；读条目字段仅为安全验证。
    archive_entry_pathname_utf8: Text,
    archive_entry_symlink: Text,
    archive_entry_hardlink: Text,
    archive_entry_filetype: unsafe extern "C" fn(Handle) -> libc::mode_t,
    archive_entry_is_encrypted: Status,
    archive_entry_size_is_set: Status,
    archive_entry_size: Number,
    archive_entry_sparse_count: Status,
}

pub(super) struct Reader<'a> {
    pub api: &'a Api,
    pub raw: Handle,
}

impl<'a> Reader<'a> {
    pub fn new(api: &'a Api) -> io::Result<Self> {
        let raw = unsafe { (api.archive_read_new)() };
        // 空指针没有可查询的错误对象，直接报告分配失败。
        if raw.is_null() {
            return Err(io::Error::other("无法分配 libarchive 读取器"));
        }
        Ok(Self { api, raw })
    }

    // ARCHIVE_WARN 也表示部分内容未处理，不能把它当作一次完整安装。
    pub fn check(&self, code: i32) -> io::Result<()> {
        if code == 0 {
            return Ok(());
        }
        let message = unsafe { (self.api.archive_error_string)(self.raw) };
        if message.is_null() {
            return Err(invalid(format!("不支持或损坏的归档（libarchive {code}）")));
        }
        // 错误字符串借自读取器，在下一次调用或释放句柄前复制。
        Err(invalid(unsafe { CStr::from_ptr(message) }.to_string_lossy().into_owned()))
    }

    pub fn enable(&self, f: Status) -> io::Result<()> {
        self.check(unsafe { f(self.raw) })
    }

    pub fn next_entry(&self) -> io::Result<Option<Handle>> {
        let mut entry = ptr::null_mut();
        let rc = unsafe { (self.api.archive_read_next_header)(self.raw, &mut entry) };
        // ARCHIVE_EOF 是唯一正常结束状态；其他非零值由 check 保留原错误。
        if rc == 1 {
            return Ok(None);
        }
        self.check(rc)?;
        Ok(Some(entry))
    }

    // 不暴露普通文件路径；libarchive 会复制此表，并在换卷时通过 procfs 重开同一 inode。
    pub fn rar_volumes(&self, parts: &[Volume]) -> io::Result<()> {
        let names: Vec<_> =
            parts.iter().map(|v| CString::new(format!("/proc/self/fd/{}", v.file.as_raw_fd())).expect("decimal FD")).collect();
        let mut pointers: Vec<_> = names.iter().map(|s| s.as_ptr()).collect();
        // NULL 是列表终止符，不能传递指向空字符串的额外卷。
        pointers.push(ptr::null());
        self.check(unsafe { (self.api.archive_read_open_filenames)(self.raw, pointers.as_ptr(), input::BLOCK) })
    }

    // 安全前提：input 的地址和缓冲区在本 reader 关闭前有效，回调期间不能从 Rust 侧访问。
    pub unsafe fn stream(&self, input: &mut input::Input<'_>, seek: bool) -> io::Result<()> {
        unsafe {
            self.check((self.api.archive_read_set_callback_data)(self.raw, ptr::from_mut(input).cast()))?;
            self.check((self.api.archive_read_set_read_callback)(self.raw, input::read_callback))?;
            // 流式 tar 可能已由 Rust 解压，不能把输出位置映射回原始卷后 seek。
            if seek {
                self.check((self.api.archive_read_set_seek_callback)(self.raw, input::seek_callback))?;
            }
            self.enable(self.api.archive_read_open1)
        }
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // 正常路径先显式 close 并检查状态，此处只销毁句柄；失败路径也不留下卷 FD。
        unsafe {
            (self.api.archive_read_free)(self.raw);
        }
    }
}

// libarchive 转换文件名时依赖当前线程的 LC_CTYPE；不改全进程的 setlocale。
pub(super) struct Utf8Locale {
    locale: libc::locale_t,
    previous: libc::locale_t,
}
impl Utf8Locale {
    pub fn enter() -> io::Result<Self> {
        let locale = unsafe { libc::newlocale(libc::LC_CTYPE_MASK, c"C.UTF-8".as_ptr(), ptr::null_mut()) };
        if locale.is_null() {
            return Err(io::Error::last_os_error());
        }
        // uselocale 失败时仍需释放新建 locale，且不能污染工作线程原设置。
        let previous = unsafe { libc::uselocale(locale) };
        if previous.is_null() {
            let error = io::Error::last_os_error();
            unsafe { libc::freelocale(locale) };
            return Err(error);
        }
        Ok(Self { locale, previous })
    }
}
impl Drop for Utf8Locale {
    fn drop(&mut self) {
        // 先恢复线程之前的 locale，再释放本次创建的对象。
        unsafe {
            libc::uselocale(self.previous);
            libc::freelocale(self.locale);
        }
    }
}
