//! 映射只占任务下的一个叶子；Prefix、Mod 和其他文件不参与解除。
//!
//! 工作区和外部根分别确权：只拥有前者和映射叶子，不能据此遍历后者。

use super::{Binding, ImportState, invalid, source};
use crate::server::{filesystem::write_new_at, game_install::layout::PREFIX, task_cache};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, ResolveFlags, mkdirat, openat2, readlinkat, renameat_with, symlinkat, unlinkat};
use rustix::io::Errno;
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

const MARKER: &str = ".ssmt4-import";

pub(super) fn task(data: &Path, id: i64) -> io::Result<File> {
    // 读取不创建 Game，所有任务祖先都必须是真实、同卷且归当前用户的目录。
    let games = task_cache::local_child(&task_cache::open_business_path(data)?, "Game".as_ref())?;
    task_cache::local_child(&games, id.to_string().as_ref())
}

pub(super) fn publish(games: &File, binding: &Binding, token: &str) -> io::Result<()> {
    // 必须独占新任务号，不能认领空目录或把链接写入现存的前缀任务。
    let id = binding.job_id.to_string();
    mkdirat(games, id.as_str(), Mode::RWXU)?;
    let task = task_cache::local_child(games, id.as_ref())?;
    mkdirat(&task, PREFIX, Mode::RWXU)?;
    // 先持久化令牌，再发布映射，因此中断不会产生无归属的可启动登记。
    write_new_at(&task, MARKER.as_ref(), |file| file.write_all(token.as_bytes()))?;
    symlinkat(&binding.root, &task, binding.folder.as_str())?;
    // 同步任务内容再同步编号目录，SQLite 提交不先于两者落盘。
    task.sync_all()?;
    games.sync_all()
}

// 复制工作区时 inode 会变化；令牌随任务搬家，但绝不证明外部目录身份。
fn owned(dir: &File, token: &str) -> io::Result<()> {
    let missing = || invalid("导入工作区缺少匹配的归属令牌");
    let Some(mut file) = task_cache::open_record(dir, MARKER.as_ref())? else { return Err(missing()) };
    // 令牌固定长度，不为未知文件的内容或改名后的路径分配内存。
    let mut stored = [0; 32];
    if file.metadata()?.len() != stored.len() as u64 {
        return Err(missing());
    }
    file.read_exact(&mut stored)?;
    if stored != token.as_bytes() {
        return Err(missing());
    }
    Ok(())
}

pub(super) fn owned_task(data: &Path, binding: &Binding, token: &str) -> io::Result<File> {
    let task = task(data, binding.job_id)?;
    owned(&task, token)?;
    Ok(task)
}

pub(super) fn verify(data: &Path, binding: &Binding, token: &str) -> Result<(), ImportState> {
    let task = task(data, binding.job_id).map_err(|e| source::directory_error(&e))?;
    owned(&task, token).map_err(|e| source::mapping_error(&e))?;
    let prefix = task_cache::local_child(&task, PREFIX.as_ref()).map_err(|e| source::directory_error(&e))?;
    source::searchable(&prefix)?;
    let mapping = Mapping { dir: &task, binding };
    if mapping.link(&binding.folder).map_err(|e| source::mapping_error(&e))?.is_none() {
        return Err(ImportState::Changed);
    }
    Ok(())
}

// 绑定固定任务的目录和映射身份；隔离和重开必须指向同一任务。
struct Mapping<'a> {
    dir: &'a File,
    binding: &'a Binding,
}

impl Mapping<'_> {
    // 固定链接本身后核对原文，不通过它打开、更新或删除源目录。
    fn link(&self, name: &str) -> io::Result<Option<File>> {
        let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let policy = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
        let file = match openat2(self.dir, name, flags, Mode::empty(), policy) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if meta.is_symlink() && meta.uid() == rustix::process::geteuid().as_raw() {
            let target = readlinkat(&file, "", Vec::new())?;
            if OsStr::from_bytes(target.as_bytes()) == self.binding.root.as_os_str() {
                return Ok(Some(file));
            }
        }
        Err(invalid("导入正文映射已被替换，未操作该路径"))
    }

    fn park(&self, private: &str, public: File) -> io::Result<()> {
        let dir = self.dir;
        let name = self.binding.folder.as_str();
        let expected = public.metadata()?;
        renameat_with(dir, name, dir, private, RenameFlags::NOREPLACE)?;
        let checked = self.check_parked(private, &expected);
        // 原名若已被其他条目占用，无覆盖还原会拒绝删除任一方。
        if checked.is_err() {
            renameat_with(dir, private, dir, name, RenameFlags::NOREPLACE)?;
        }
        checked
    }

    // 改名后只删除刚才固定的 inode，避免外部操作在核对后调换原名。
    fn check_parked(&self, name: &str, expected: &std::fs::Metadata) -> io::Result<()> {
        let file = self.link(name)?.ok_or_else(|| invalid("已隔离的导入映射丢失"))?;
        let moved = file.metadata()?;
        if moved.dev() != expected.dev() || moved.ino() != expected.ino() {
            return Err(invalid("隔离期间导入映射已变化"));
        }
        Ok(())
    }
}

pub(super) fn detach(data: &Path, binding: &Binding, token: &str) -> io::Result<()> {
    let dir = match owned_task(data, binding, token) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mapping = Mapping { dir: &dir, binding };
    let private = format!("{MARKER}-{token}");
    let parked = mapping.link(&private)?;
    if let Some(public) = mapping.link(&binding.folder)? {
        // 中断后重试可以删除已隔离的链接，但不接受同时出现两个匹配名。
        if parked.is_some() {
            return Err(invalid("导入映射与隔离条目同时存在"));
        }
        mapping.park(&private, public)?;
    } else if parked.is_none() {
        return Ok(());
    }
    // unlinkat 不跟随链接，也不清理 Prefix、Mods 或不存在的外盘。
    unlinkat(&dir, private.as_str(), AtFlags::empty())?;
    dir.sync_all()
}
