//! 外部根由路径和目录代次共同定位；打不开时不按同名目录重新认领。

use super::{ImportState, invalid};
use crate::server::filesystem::{descriptor, open_existing};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use std::{
    fs::{self, File},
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
        let path = path.canonicalize()?;
        // 别名只在用户选择时解析；后续打开不允许路径的祖先变成链接。
        if path.to_str().is_none_or(|name| name.chars().any(char::is_control)) {
            return Err(invalid("外部游戏根不是可显示的 UTF-8 路径"));
        }
        let directory = open_existing(&path)?;
        Ok(Self { path, id: identity(&directory)?, directory })
    }
}

fn identity(dir: &File) -> io::Result<Identity> {
    let meta = dir.metadata()?;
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
    let found = File::from(openat2(dir, path, flags, Mode::empty(), policy)?);
    if &identity(&found)? != expected {
        return Err(invalid("C: 游戏正文与所选的目录身份不符"));
    }
    Ok(())
}

// ENOENT 保留离线登记；还能看到目录但其身份不符时要求用户重新确认。
pub(super) fn attached(path: &Path, id: &Identity) -> io::Result<Result<File, ImportState>> {
    let dir = match open_existing(path) {
        Ok(dir) => dir,
        Err(e) if disconnected(&e) => return Ok(Err(ImportState::Offline)),
        Err(e) if changed(&e) => return Ok(Err(ImportState::Changed)),
        Err(e) => return Err(e),
    };
    if &identity(&dir)? != id {
        return Ok(Err(ImportState::Changed));
    }
    Ok(Ok(dir))
}

// 入口仅从已固定的源根打开，不跟随链接或第二个挂载去找同名程序。
pub(super) fn entry_present(root: &File, entry: &str) -> io::Result<bool> {
    let policy = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
    let file = openat2(root, entry, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), policy);
    match file.map(File::from).map_err(io::Error::from).and_then(readable) {
        Err(e) if changed(&e) || matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => Ok(false),
        result => result,
    }
}

fn readable(file: File) -> io::Result<bool> {
    // O_PATH 先排除 FIFO、目录和设备，再对同一 inode 验证读权限。
    let regular = file.metadata()?.is_file();
    if regular {
        let opened = File::open(descriptor(&file))?;
        drop(opened);
    }
    Ok(regular)
}

// 路径形状不符和普通 I/O 失败不同，权限错误仍交给调用者报告。
pub(super) fn changed(error: &io::Error) -> bool {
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
