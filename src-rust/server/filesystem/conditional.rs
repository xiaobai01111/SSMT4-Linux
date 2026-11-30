//! 同卷隔离只移动或解除一个叶子。持久事务层决定允许的阶段，这里不递归处理正文。

use super::{FileIdentity, FileMark, descriptor, remove_held_dir};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, ResolveFlags, openat2, renameat_with, unlinkat};
use rustix::io::Errno;
use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

// 编号还参与配置区日志定位，但该前缀不能单独证明目录属于应用。
const PREFIX: &str = ".ssmt4-cache-release-";
const BODY: &str = "body";
const LOCAL: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_XDEV).union(ResolveFlags::NO_SYMLINKS);

pub(crate) struct Isolation<'a> {
    // 持有业务打开的父目录，隔离创建、移入与还原都依赖这个描述符。
    parent: &'a File,
    name: String,
    private: File,
}

impl<'a> Isolation<'a> {
    pub(crate) fn reserve(parent: &'a File) -> io::Result<Self> {
        let staged = Self::reserve_deferred(parent)?;
        // 单项事务的配置日志落盘前，先持久化原卷上的隔离名。
        parent.sync_all()?;
        Ok(staged)
    }

    pub(crate) fn reserve_deferred(parent: &'a File) -> io::Result<Self> {
        // 关闭 TempDir 的递归析构；即使后续登记失败也只能通过 rmdir 移除空隔离。
        let path = tempfile::Builder::new()
            .prefix(PREFIX)
            .rand_bytes(16)
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(descriptor(parent))?
            .keep();
        let name = path.file_name().and_then(OsStr::to_str).ok_or_else(|| invalid("隔离目录缺少名称"))?.to_owned();
        let private = open_directory(parent, &name)?.ok_or_else(|| invalid("隔离目录已丢失"))?;
        Ok(Self { parent, name, private })
    }

    pub(crate) fn token(&self) -> &str {
        &self.name[PREFIX.len()..]
    }

    pub(crate) fn identity(&self) -> io::Result<FileIdentity> {
        // 隔离目录 mtime 在移入正文后自然变化，持久日志绑定不可重指的目录身份。
        Ok(FileMark::capture(&self.private)?.identity)
    }

    pub(crate) fn reopen(parent: &'a File, token: &str, expected: FileIdentity) -> io::Result<Option<Self>> {
        // 日志名字自行校验。即使用户创建同名前缀，也须匹配原始固定目录身份。
        if !valid_token(token) {
            return Err(invalid("隔离记录编号无效"));
        }
        let name = format!("{PREFIX}{token}");
        let Some(private) = open_directory(parent, &name)? else {
            return Ok(None);
        };
        let found = Self { parent, name, private };
        if found.identity()? != expected {
            return Err(invalid("原隔离目录已经换绑"));
        }
        Ok(Some(found))
    }

    pub(crate) fn take(&self, name: &OsStr) -> io::Result<()> {
        // 私有槽也使用无覆盖改名，同名异常条目保留给恢复诊断。
        self.attached()?;
        Ok(renameat_with(self.parent, leaf(name)?, &self.private, BODY, RenameFlags::NOREPLACE)?)
    }

    pub(crate) fn restore(&self, name: &OsStr) -> io::Result<()> {
        // 新文件、目录或链接占用原名都须保留。失败时隔离正文留在原位。
        self.attached()?;
        Ok(renameat_with(&self.private, BODY, self.parent, leaf(name)?, RenameFlags::NOREPLACE)?)
    }

    pub(crate) fn body(&self) -> io::Result<Option<FileMark>> {
        leaf_mark(&self.private, OsStr::new(BODY))
    }

    pub(crate) fn discard(&self, expected: &FileMark) -> io::Result<()> {
        // 确认当前隔离正文就是改名后再次固定的对象。空目录才允许 rmdir。
        self.attached()?;
        let found = self.body()?;
        if found.as_ref() != Some(expected) || !expected.ordinary_leaf() {
            return Err(invalid("隔离正文已经变化"));
        }
        let flags = if expected.directory { AtFlags::REMOVEDIR } else { AtFlags::empty() };
        Ok(unlinkat(&self.private, BODY, flags)?)
    }

    pub(crate) fn sync(&self) -> io::Result<()> {
        // 两个目录必须在日志推进前同步；只写日志无法证明原名是否仍存在。
        self.private.sync_all()?;
        self.parent.sync_all()
    }

    pub(crate) fn finish(&self) -> io::Result<()> {
        self.remove_empty()?;
        self.parent.sync_all()
    }

    pub(crate) fn remove_empty(&self) -> io::Result<()> {
        // 父目录下的名称若被调换，文件系统助手拒绝移除替代目录。
        remove_held_dir(self.parent, self.name.as_str(), &self.private)
    }

    fn attached(&self) -> io::Result<()> {
        // 持有的隔离描述符可能已脱离原名。任何正文动作前先拒绝这类搬移。
        let named = open_directory(self.parent, &self.name)?.ok_or_else(|| invalid("原隔离目录已移动"))?;
        if FileMark::capture(&named)?.identity != self.identity()? {
            return Err(invalid("原隔离目录已经换绑"));
        }
        Ok(())
    }
}

pub(crate) fn valid_token(token: &str) -> bool {
    // 与 tempfile 的固定随机名一致，拒绝注入父级组件或其他文件名别名。
    token.len() == 16 && token.bytes().all(|ch| ch.is_ascii_alphanumeric())
}

pub(crate) fn leaf_mark(parent: &File, name: &OsStr) -> io::Result<Option<FileMark>> {
    // O_PATH 不读取内容，也不会激活 FIFO 或设备；类型交由固定印记检查。
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pin = openat2(parent, leaf(name)?, flags, Mode::empty(), LOCAL);
    optional(pin.map(File::from))?.map(|file| FileMark::capture(&file)).transpose()
}

fn open_directory(parent: &File, name: &str) -> io::Result<Option<File>> {
    // 仅明确缺失可继续处理已提交的终态，挂载或符号链接异常直接报错。
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
    let opened = openat2(parent, name, flags, Mode::empty(), LOCAL);
    let Some(dir) = optional(opened.map(File::from))? else {
        return Ok(None);
    };
    let mode = dir.metadata()?;
    if mode.uid() != rustix::process::geteuid().as_raw() || mode.mode() & 0o077 != 0 {
        return Err(invalid("隔离目录所有者或权限发生变化"));
    }
    Ok(Some(dir))
}

fn optional<T>(opened: Result<T, Errno>) -> io::Result<Option<T>> {
    match opened {
        Err(Errno::NOENT) => Ok(None),
        result => result.map(Some).map_err(io::Error::from),
    }
}

fn leaf(name: &OsStr) -> io::Result<&OsStr> {
    // 保留原始字节。前导目录、尾部分隔符及相对上级都不允许作为操作数。
    Path::new(name).file_name().filter(|leaf| *leaf == name).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, crate::UiIssue::new("cache.reason.singleLeafRequired", "解绑要求单一叶名"))
    })
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
