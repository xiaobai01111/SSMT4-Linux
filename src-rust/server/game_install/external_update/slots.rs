//! 同卷私有槽先落盘，再移动旧正文；中断后只能重放同一令牌和同一成员。

use super::{disk, invalid};
use crate::server::{
    filesystem::{descriptor, remove_held_dir, write_new_at},
    game_install::manifest,
    task_cache,
};
use rustix::fs::{Dir, RenameFlags, renameat_with};
use std::{
    fs::{File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
};

pub(super) const PREFIX: &str = ".ssmt4-update-";
const OWNER: &str = "owner";

// 同一个根内的单次更新只需一个确定目录，应用每次只打开本成员的两个叶名。
pub(super) struct Slots {
    pub dir: File,
    pub name: String,
}

impl Slots {
    // 槽存在但归属不符不是未开始；不能改用随机路径绕过旧事务。
    pub fn reopen(root: &File, token: &str) -> io::Result<Option<Self>> {
        let name = slot_name(token)?;
        let dir = match task_cache::local_child(root, name.as_ref()) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if dir.metadata()?.mode() & 0o077 != 0 || !owned(&dir, token)? {
            return Err(invalid("外部更新隔离目录归属异常"));
        }
        Ok(Some(Self { dir, name }))
    }

    // 令牌只标识本次事务；空目录、碰撞名称和损坏的标记不能自动认领。
    pub fn reserve(root: &File, token: &str) -> io::Result<Self> {
        let name = slot_name(token)?;
        // 在随机目录先写归属，再一次改名发布；重启不能认领缺失令牌的同名目录。
        let path = tempfile::Builder::new().prefix(PREFIX).permissions(Permissions::from_mode(0o700)).tempdir_in(descriptor(root))?.keep();
        let temporary = path.file_name().ok_or_else(|| invalid("外部更新隔离目录缺少名称"))?;
        let dir = task_cache::local_child(root, temporary)?;
        write_new_at(&dir, OWNER.as_ref(), |file| file.write_all(token.as_bytes()))?;
        renameat_with(root, temporary, root, name.as_str(), RenameFlags::NOREPLACE)?;
        root.sync_all()?;
        let slots = Self { dir, name };
        slots.check(root)?;
        Ok(slots)
    }

    // 保持同一个已固定槽，不能借用用户在创建后移入的同名目录。
    pub fn check(&self, root: &File) -> io::Result<()> {
        let named = task_cache::local_child(root, self.name.as_ref())?.metadata()?;
        let held = self.dir.metadata()?;
        if (named.dev(), named.ino()) != (held.dev(), held.ino()) || held.mode() & 0o077 != 0 {
            return Err(invalid("外部更新隔离目录已换绑"));
        }
        Ok(())
    }

    // 涉及两端的目录项都要在主机记录成功前同步。
    pub fn sync(&self, parent: &File) -> io::Result<()> {
        self.dir.sync_all()?;
        parent.sync_all()
    }
}

fn owned(dir: &File, token: &str) -> io::Result<bool> {
    // 固定宽度令牌不能被改成无限读取的文件，也不能借壳指向其他卷。
    let Some(mut marker) = task_cache::open_record(dir, OWNER.as_ref())? else { return Ok(false) };
    let mut bytes = [0; 32];
    if marker.metadata()?.len() != bytes.len() as u64 {
        return Ok(false);
    }
    marker.read_exact(&mut bytes)?;
    Ok(bytes == token.as_bytes())
}

// 仅把确认令牌转成单组件名，禁止从计划或输入接收隔离路径。
fn slot_name(token: &str) -> io::Result<String> {
    if !manifest::hex(token, 32) {
        return Err(invalid("外部更新令牌无效"));
    }
    Ok(format!("{PREFIX}{token}"))
}

// 即使事务记录其余阶段都成功，也不清理仍有可恢复数据的目录。
fn empty(slots: &Slots) -> io::Result<()> {
    for item in Dir::read_from(&slots.dir)? {
        if !matches!(item?.file_name().to_bytes(), b"." | b".." | b"owner") {
            return Err(invalid("外部更新隔离目录仍保有待处理文件"));
        }
    }
    Ok(())
}

// 完成不代表拥有外部根，只结算本次确认令牌分配的私有目录。
pub(crate) fn finish((root, token): (&File, &str)) -> io::Result<()> {
    disk::check_root(root)?;
    let Some(slots) = Slots::reopen(root, token)? else { return Ok(()) };
    empty(&slots).map_err(|error| super::at(&slots.name, error))?;
    slots.check(root)?;
    // 先移走空事务，重试不能看到删了一半的归属；绝不递归清理正文或未知文件。
    let retired = format!("{PREFIX}done-{}", uuid::Uuid::new_v4().simple());
    renameat_with(root, slots.name.as_str(), root, retired.as_str(), RenameFlags::NOREPLACE)?;
    root.sync_all()?;
    task_cache::remove_at(&slots.dir, OWNER)?;
    remove_held_dir(root, retired.as_str(), &slots.dir)?;
    root.sync_all()
}
