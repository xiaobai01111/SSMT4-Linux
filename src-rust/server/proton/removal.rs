//! 卸载只认登记和本类收据；隔离后改用两个短期目录身份，不依赖可能已删掉的收据。

use super::{
    catalog::valid_id,
    kind::Kind,
    layout, legacy,
    library::{Library, read_receipt},
    registry::{self, Row},
};
use crate::server::filesystem::{clear_directory, descriptor, remove_held_dir};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, ResolveFlags, openat2, renameat_with, statat};
use rustix::io::Errno;
use std::{
    fs::{File, Permissions},
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

const PREFIX: &str = ".remove-";
const REMOVED: &str = "removed";
const DIRECTORY: OFlags = OFlags::DIRECTORY.union(OFlags::CLOEXEC).union(OFlags::NOFOLLOW);

fn conflict() -> io::Error {
    io::Error::other("组件卸载的目录、收据或隔离凭据不符，已保留登记，请核对原目录")
}

// 仅 ENOENT 代表路径确实消失；目录链接、权限错误均需退出并保留证据。
fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// 文件名不足以证明仍是持有的对象，删除目录项前再次按父 FD 查验。
fn named(parent: &File, name: impl rustix::path::Arg, held: &File) -> io::Result<()> {
    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let meta = held.metadata()?;
    if (stat.st_dev, stat.st_ino) != (meta.dev(), meta.ino()) {
        return Err(conflict());
    }
    Ok(())
}

// 包括悬空链接在内，任何目录项都占名；权限问题不能被当作缺失。
fn absent(parent: &File, name: &str) -> io::Result<()> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => Err(conflict()),
    }
}

fn private(parent: &File, token: &str) -> io::Result<File> {
    // 数据库不是路径输入通道，隔离入口只能是本模块生成的单一名字。
    let suffix = token.strip_prefix(PREFIX).ok_or_else(conflict)?;
    if suffix.len() != 16 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(conflict());
    }
    let file = File::from(openat2(parent, token, DIRECTORY, Mode::empty(), ResolveFlags::NO_XDEV)?);
    let meta = file.metadata()?;
    // 隔离目录一旦对其他用户开放，就不再满足签发凭据时的私有性。
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(conflict());
    }
    Ok(file)
}

// 只比较签发过的原始字段；历史缺省字段由登记行统一解释，不能在这里猜测。
fn receipt(kind: Kind, row: &Row, directory: &File) -> io::Result<()> {
    if !row.matches(&read_receipt(kind, directory)?) {
        return Err(conflict());
    }
    Ok(())
}

/// 仅把空隔离目录交给恢复流程。意图未持久化前不移动、不编辑版本树。
fn reserve(library: &Library, row: &Row) -> io::Result<()> {
    library.roots_attached()?;
    let family = layout::open_dir(&library.published_root, &row.family_dir)?;
    let version = layout::open_dir(&family, &row.version_dir)?;
    receipt(library.kind, row, &version)?;
    let object_id = layout::identity(&version)?;
    // 失败时也不能让 TempDir 按旧名字递归清理；只允许 rmdir 已核实的空目录。
    let path = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(16)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(descriptor(&family))?
        .keep();
    let token = path.file_name().and_then(|n| n.to_str()).ok_or_else(conflict)?;
    let stage = private(&family, token)?;
    let persist = || {
        let staging_id = layout::identity(&stage)?;
        stage.sync_all()?;
        family.sync_all()?;
        registry::removing(library.kind, row, (token, object_id, staging_id))
    };
    // 确认事务未生效才撤回空目录；若库已离线则保留凭据，等下次取得锁再核对。
    let Err(error) = persist() else { return Ok(()) };
    if registry::get_by_id(library.kind, &row.id)?.is_some_and(|r| r.state == "installed") {
        remove_held_dir(&family, token, &stage)?;
        family.sync_all()?;
    }
    Err(error)
}

// 数据库只在 removing 阶段持有这份凭据。恢复时不能按剩余空间重新选择路径。
struct Removal<'a> {
    library: &'a Library,
    row: &'a Row,
    family: File,
    token: &'a str,
    object_id: [u8; 16],
    staging_id: [u8; 16],
}

impl Removal<'_> {
    /// 目录句柄固定旧对象，但类别锁和发布路径必须仍属于当前活动根。
    fn anchor(&self) -> io::Result<()> {
        self.library.roots_attached()?;
        named(&self.library.published_root, self.row.family_dir.as_str(), &self.family)
    }

    // 原版本名不能在隔离后被任意新条目占用，否则不签发成功回执。
    fn vacant(&self) -> io::Result<()> {
        self.anchor()?;
        absent(&self.family, &self.row.version_dir)
    }

    /// 尚未隔离时重验 FD 读取的收据，不把只有路径相同的替代品挪到暂存区。
    fn isolate(&self, source: &File, stage: &File) -> io::Result<()> {
        if self.row.detached || layout::identity(source)? != self.object_id {
            return Err(conflict());
        }
        receipt(self.library.kind, self.row, source)?;
        self.anchor()?;
        named(&self.family, self.token, stage)?;
        named(&self.family, self.row.version_dir.as_str(), source)?;
        // 目标存在、跨挂载或原目录无法移动时直接失败，绝不覆盖隔离名或复制代替。
        Ok(renameat_with(&self.family, self.row.version_dir.as_str(), stage, REMOVED, RenameFlags::NOREPLACE)?)
    }

    fn clean(&self, stage: &File) -> io::Result<()> {
        self.vacant()?;
        named(&self.family, self.token, stage)?;
        let moved = optional(layout::open_dir(stage, REMOVED))?;
        if let Some(file) = &moved
            && layout::identity(file)? != self.object_id
        {
            return Err(conflict());
        }
        if !self.row.detached {
            // 上次可能死于 rename 返回后。收据及两侧目录都要重验、同步，才能开始删文件。
            receipt(self.library.kind, self.row, moved.as_ref().ok_or_else(conflict)?)?;
            stage.sync_all()?;
            self.family.sync_all()?;
            registry::detached(self.library.kind, self.row)?;
        }
        if let Some(file) = moved {
            // 等待数据库提交期间，用户也可能恢复原名或挪走隔离树，删字节前再核对。
            self.vacant()?;
            named(&self.family, self.token, stage)?;
            named(stage, REMOVED, &file)?;
            clear_directory(&file)?;
            remove_held_dir(stage, REMOVED, &file)?;
        }
        stage.sync_all()?;
        // 隔离区内若多了别的对象，只报目录非空，不递归清除那些内容。
        remove_held_dir(&self.family, self.token, stage)
    }

    /// 未隔离而缺一侧证据时保留意图；已隔离的部分树允许没有收据。
    fn resume(&self) -> io::Result<()> {
        self.anchor()?;
        let source = optional(layout::open_dir(&self.family, &self.row.version_dir))?;
        if let Some(stage) = optional(private(&self.family, self.token))? {
            if layout::identity(&stage)? != self.staging_id {
                return Err(conflict());
            }
            if let Some(file) = source {
                self.isolate(&file, &stage)?;
            }
            self.clean(&stage)?;
        } else if !self.row.detached || source.is_some() {
            return Err(conflict());
        }
        // 隔离已持久化且两边都空，也包括上次删完文件、尚未提交删除登记的窗口。
        self.family.sync_all()?;
        self.vacant()?;
        absent(&self.family, self.token)?;
        registry::removed(self.library.kind, self.row)
    }
}

/// 仅由持有同一类别目录锁的调用者推进，提交失败可在下次取得锁时重试。
pub(super) fn recover(library: &Library, row: &Row) -> io::Result<()> {
    if row.state != "removing" {
        return Err(conflict());
    }
    Removal {
        library,
        row,
        family: layout::open_dir(&library.published_root, &row.family_dir)?,
        token: row.remove_token.as_deref().ok_or_else(conflict)?,
        object_id: row.object_id.ok_or_else(conflict)?,
        staging_id: row.staging_id.ok_or_else(conflict)?,
    }
    .resume()
}

/// 接受发布标识而非路径。外部导入项和无登记的目录均不能进入隔离流程。
pub(super) fn uninstall(kind: Kind, id: &str) -> io::Result<()> {
    if !valid_id(id) {
        return Err(io::Error::other("版本标识无效"));
    }
    let library = Library::lock(kind)?;
    // 已有同一个卸载请求时直接续做；先做全库重放再查行会把成功误报成未安装。
    if let Some(row) = registry::get_by_id(kind, id)?
        && row.state == "removing"
    {
        return recover(&library, &row);
    }
    let warnings = legacy::replay(&library)?;
    let row = registry::get_by_id(kind, id)?.ok_or_else(|| match warnings.into_iter().next() {
        Some(reason) => io::Error::other(reason),
        None => io::Error::other("只能卸载由 SSMT4 安装的版本"),
    })?;
    if row.state != "installed" {
        return Err(conflict());
    }
    reserve(&library, &row)?;
    let intent = registry::get_by_id(kind, id)?.ok_or_else(conflict)?;
    recover(&library, &intent)
}
