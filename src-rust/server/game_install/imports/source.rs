//! 外部根由路径和目录代次共同定位；打不开时不按同名目录重新认领。

use super::{ImportState, invalid};
use crate::server::filesystem::{descriptor, open_existing};
use rustix::fs::{Access, AtFlags, CWD, Mode, OFlags, ResolveFlags, accessat, openat2};
use std::{
    fs::{self, File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

// 设备、inode 和创建时间各占固定宽度；这些字节是证明，不是用于展示的编号。
pub(super) type Identity = [u8; 32];

pub(super) struct Source {
    pub(super) path: PathBuf,
    pub(super) id: Identity,
    pub(super) directory: File,
}

impl Source {
    pub(super) fn select(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(invalid("外部游戏根必须是绝对目录"));
        }
        let path = path.canonicalize().map_err(|e| root_lookup_error(&e).error())?;
        // 别名只在用户选择时解析；后续打开不允许路径的祖先变成链接。
        if path.to_str().is_none_or(|name| name.chars().any(char::is_control)) {
            return Err(invalid("外部游戏根不是可显示的 UTF-8 路径"));
        }
        let directory = open_root(&path).map_err(ImportState::error)?;
        let id = directory.metadata().and_then(|meta| identity(&meta)).map_err(|e| probe_error(&e).error())?;
        Ok(Self { path, id, directory })
    }
}

fn identity(meta: &Metadata) -> io::Result<Identity> {
    // inode 可能被回收，ctime 又会随正常更新变化；出生时间才区分目录代次。
    let birth = meta.created()?.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    // 保留 dev_t 与 ino_t 的全宽，不把 inode 经过 JSON 数字传给界面。
    let mut id = [0; 32];
    let parts = [meta.dev(), meta.ino(), birth.as_secs(), u64::from(birth.subsec_nanos())];
    for (slot, value) in id.as_chunks_mut::<8>().0.iter_mut().zip(parts) {
        *slot = value.to_le_bytes();
    }
    Ok(id)
}

// C: 子目录仅在确实从原任务的 drive_c 打开时获得相对定位，不穿越嵌套挂载。
pub(super) fn check_child(dir: &File, path: &Path, expected: &Identity) -> io::Result<()> {
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let policy = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    let found = File::from(openat2(dir, path, flags, Mode::empty(), policy).map_err(|e| directory_error(&e.into()).error())?);
    verify_identity(&found, expected).map_err(ImportState::error)
}

// 只有安全路径查找才能证明目录脱离；读取已打开的句柄失败不等于掉盘。
pub(super) fn attached(path: &Path, id: &Identity) -> Result<File, ImportState> {
    let dir = open_root(path)?;
    verify_identity(&dir, id)?;
    Ok(dir)
}

fn open_root(path: &Path) -> Result<File, ImportState> {
    // 选择时已规范化的路径和保存后的原路径用同一套安全查找分类。
    open_existing(path).map_err(|e| root_lookup_error(&e))
}

fn verify_identity(dir: &File, expected: &Identity) -> Result<(), ImportState> {
    let meta = dir.metadata().map_err(|e| probe_error(&e))?;
    // 设备或 inode 不符时，不让替代文件系统缺少出生时间掩盖已证实的变化。
    if expected[..8] != meta.dev().to_le_bytes() || expected[8..16] != meta.ino().to_le_bytes() {
        return Err(ImportState::Changed);
    }
    if &identity(&meta).map_err(|e| probe_error(&e))? != expected {
        return Err(ImportState::Changed);
    }
    Ok(())
}

fn root_lookup_error(error: &io::Error) -> ImportState {
    if disconnected(error) { ImportState::Offline } else { mapping_error(error) }
}

// O_RDONLY 能读取目录项，但不保证可搜索目录；空入口和私有 Prefix 也要核对搜索权限。
pub(super) fn searchable(dir: &File) -> Result<(), ImportState> {
    let policy = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
    openat2(dir, ".", OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), policy).map(drop).map_err(|e| probe_error(&e.into()))
}

// 入口只在已验证的根内查找；只有这里的 ENOENT 能证明路径缺失。
pub(super) fn entry_state(root: &File, entry: &str, executable: bool) -> ImportState {
    if entry.is_empty() {
        return searchable(root).err().unwrap_or(ImportState::Ready);
    }
    let policy = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
    let pinned = match openat2(root, entry, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), policy) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return ImportState::MissingEntry,
        Err(e) => return probe_error(&e.into()),
    };
    pinned_entry_state(&pinned, executable)
}

fn pinned_entry_state(pinned: &File, executable: bool) -> ImportState {
    // O_PATH 先排除 FIFO、目录和设备。执行权限由内核检查，涵盖 ACL 和 noexec 挂载。
    match pinned.metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return ImportState::Unknown,
        Err(e) => return probe_error(&e),
    }
    // 对固定句柄做权限探测，绝不在登记时尝试运行用户文件。
    let result = if executable {
        accessat(CWD, descriptor(pinned), Access::EXEC_OK, AtFlags::EACCESS).map_err(io::Error::from)
    } else {
        let readable = File::open(descriptor(pinned));
        readable.map(drop)
    };
    match result {
        Ok(()) => ImportState::Ready,
        Err(error) => probe_error(&error),
    }
}

pub(super) fn probe_error(error: &io::Error) -> ImportState {
    if error.kind() == io::ErrorKind::PermissionDenied { ImportState::AccessDenied } else { ImportState::Unknown }
}

pub(super) fn mapping_error(error: &io::Error) -> ImportState {
    if let Some(state) = crate::UiIssue::from_io(error).and_then(|issue| ImportState::from_code(issue.code)) {
        return state;
    }
    if changed(error) { ImportState::Changed } else { probe_error(error) }
}

pub(super) fn directory_error(error: &io::Error) -> ImportState {
    if error.raw_os_error() == Some(libc::ENOENT) { ImportState::Changed } else { mapping_error(error) }
}

// 只有目录或映射的已知变化才归为 changed；入口的错误形状不代表入口已消失。
fn changed(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::InvalidData || matches!(error.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP | libc::EXDEV))
}

pub(super) fn missing_or_changed(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || changed(error)
}

fn disconnected(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESTALE | libc::ENODEV))
}

pub(super) fn overlaps(root: &Path, other: &Path) -> io::Result<bool> {
    if root.starts_with(other) || other.starts_with(root) {
        return Ok(true);
    }
    Ok(has_ancestor(root, other)? || has_ancestor(other, root)?)
}

// 路径分量处理离线登记；在线时还比较 inode，识别祖先经不同挂载名出现的情形。
fn has_ancestor(path: &Path, anchor: &Path) -> io::Result<bool> {
    let Some(anchor) = node(anchor)? else { return Ok(false) };
    for ancestor in path.ancestors() {
        if node(ancestor)? == Some(anchor) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn node(path: &Path) -> io::Result<Option<(u64, u64)>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some((meta.dev(), meta.ino()))),
        Err(e) if disconnected(&e) || changed(&e) => Ok(None),
        Err(e) => Err(e),
    }
}
