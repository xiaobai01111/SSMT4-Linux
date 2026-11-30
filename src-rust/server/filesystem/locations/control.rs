//! 索引目录锁串行化计划更新和启动交接。会话租约另用目录，允许运行时保存待迁移计划。
//! 锁序为索引、布局租约、下载服务锁；在源写入完成后才确认元数据恢复点。
//! 业务启动只持布局租约，不在整个桌面会话内占用索引锁。

use super::{Choices, FILE, Paths, State, check_development_layouts, defaults, directory, recovery, transfer, user_dir};
use crate::{
    UiIssue,
    server::{
        filesystem::{descriptor, write_at},
        metadata::{self, installs},
    },
};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, openat, renameat_with, statat};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(super) struct Control {
    pub(super) home: PathBuf,
    directory: File,
}

pub(super) fn check_owned(meta: &std::fs::Metadata) -> io::Result<()> {
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "存储索引的权限或所有者异常"));
    }
    Ok(())
}

pub(super) fn open_directory(home: &Path) -> io::Result<File> {
    directory::existing(&user_dir::open_existing(home)?)
}

// O_PATH 先固定目录项，在确认普通文件前不会读取设备或阻塞在 FIFO 上。
fn open_index(directory: &File) -> io::Result<File> {
    let pinned = File::from(openat(directory, FILE, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?);
    let info = pinned.metadata()?;
    if !info.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "存储索引不是普通文件"));
    }
    check_owned(&info)?;
    let readable = File::open(descriptor(&pinned));
    readable.map_err(|error| io::Error::new(error.kind(), format!("打开已验证的存储索引：{error}")))
}

/// 比较的是索引原件字节而非解析结果，损坏的索引也能按报告绑定恢复。
pub(super) fn index_witness(directory: &File) -> io::Result<String> {
    let mut hash = Sha256::new();
    crate::checksum::update(open_index(directory)?, &mut hash)?;
    Ok(crate::checksum::hex(hash.finalize()))
}

fn load(directory: &File) -> io::Result<State> {
    match open_index(directory) {
        Ok(mut file) => {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(serde_json::from_slice(&bytes)?)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(State::default()),
        Err(error) => Err(error),
    }
}

pub(super) fn stored_state(home: &Path) -> io::Result<State> {
    // 单纯查询默认布局不创建目录；原子替换保证读者不会见到半份 JSON。
    match open_directory(home) {
        Ok(directory) => load(&directory),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(State::default()),
        Err(error) => Err(error),
    }
}

impl Control {
    /// 索引固定在默认根；主数据迁移时保留这个目录及其锁的身份。
    pub(super) fn current() -> io::Result<Self> {
        // 索引读写、布局租约降级和发布顺序都依赖同一个目录锁。
        let home = user_dir::storage_base()?;
        check_development_layouts(&[&defaults(&home)])?;
        let directory = directory::locked(&home)?;
        Ok(Self { home, directory })
    }

    pub(super) fn state(&self) -> io::Result<State> {
        let state = load(&self.directory)?;
        if crate::development_resources().is_some() {
            check_development_layouts(&[&state.active.resolve(&self.home)])?;
        }
        Ok(state)
    }

    // 索引替换与目录同步复用受限根目录的持久化写入。
    pub(super) fn save(&self, state: &State) -> io::Result<()> {
        save_index(&self.directory, state)
    }

    /// 仅发布活动选择才产生恢复点，计划、迁移错误和旧版日志选项不纳入载荷。
    pub(super) fn save_active(&self, before: &Choices, state: &State) -> io::Result<()> {
        let before = recovery::project(&self.home, before)?;
        let after = recovery::project(&self.home, &state.active)?;
        let change = metadata::prepare_change(("layout", "active"), before.as_ref(), after.as_ref())?;
        let written = self.save(state);
        written.map_err(|error| self.active_save_issue(&state.active, error))?;
        // 写入成功但回读或确认失败时，提醒调用方不要重新发布同一个计划。
        if change.is_some() {
            let actual =
                self.state().and_then(|readback| recovery::project(&self.home, &readback.active)).map_err(metadata::unprotected)?;
            metadata::finish(change, actual.as_ref())?;
        }
        Ok(())
    }

    fn active_save_issue(&self, expected: &Choices, write_error: io::Error) -> io::Error {
        // 原子替换可能成功后才在同步目录时出错。只有回读确认活动选择才声明已保存。
        match self.state() {
            Ok(actual) if actual.active.same_overrides(expected) => metadata::unprotected(write_error),
            _ => write_error,
        }
    }

    pub(super) fn startup_gate(&self) -> io::Result<File> {
        user_dir::open_child(&self.directory, Path::new("startup"))
    }

    fn lease(&self) -> io::Result<File> {
        user_dir::open_child(&self.directory, Path::new("sessions"))
    }

    pub(super) fn exclusive<T>(&self, f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let lease = self.lease()?;
        if !try_exclusive(&lease)? {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "其他会话仍在使用存储目录"));
        }
        f()
    }

    /// 手动检查无需执行布局迁移。仅在没有活动会话时允许打开真实档案做离线采集。
    pub(super) fn observe<T>(self, inspect: impl FnOnce(bool) -> io::Result<T>) -> io::Result<T> {
        let lease = self.lease()?;
        let exclusive = try_exclusive(&lease)?;
        if !exclusive {
            lease.lock_shared()?;
        }
        // 校验期间继续固定布局，但普通会话仍可保存待迁移计划。
        drop(self);
        inspect(exclusive)
    }

    pub(super) fn recovery_session(&self, f: impl FnOnce(bool) -> io::Result<bool>) -> io::Result<File> {
        let lease = self.lease()?;
        let exclusive = try_exclusive(&lease)?;
        // 恢复选择先基于原布局应用，之后才允许执行原有的布局迁移计划。
        if f(exclusive)? && exclusive {
            self.activate_offline(self.state()?)?;
        }
        lease.lock_shared()?;
        Ok(lease)
    }

    /// 返回值必须活到所有使用目录的对象释放后，含数据库和日志归档。
    pub(super) fn session(&self, activate: bool) -> io::Result<File> {
        let lease = self.lease()?;
        if activate {
            self.activate(&lease)?;
        }
        // 索引锁仍由 self 持有，独占降为共享期间没有别的迁移能插入。
        lease.lock_shared()?;
        Ok(lease)
    }

    fn activate(&self, lease: &File) -> io::Result<()> {
        let state = self.state()?;
        if state.pending.is_some() && try_exclusive(lease)? {
            self.activate_offline(state)?;
        }
        Ok(())
    }

    fn activate_offline(&self, mut state: State) -> io::Result<()> {
        let Some(plan) = &state.pending else {
            return Ok(());
        };
        // 旧会话持有共享租约时，调用方不会进入此阶段。
        let old = state.active.resolve(&self.home);
        transfer::validate_layout(&self.home, &old)?;
        let new = plan.next.resolve(&self.home);
        // 旧版本只改变日志位置的待办不再触碰目录。
        if old == new {
            return self.publish(&mut state, (&old, &new), None);
        }
        let result = check_development_layouts(&[&new]).and_then(|()| transfer::migrate(&self.home, (&old, &new), plan));
        let transfer::Migration { lease: _old_service, bindings } = match result {
            Ok(migration) => migration,
            // 发布前失败仍可用旧布局；保留计划和结构化原因供下次启动交接。
            Err(error) => {
                state.save_error(error);
                return self.save(&state);
            }
        };
        self.publish(&mut state, (&old, &new), bindings)
    }

    fn publish(
        &self,
        state: &mut State,
        (source, destination): (&Paths, &Paths),
        bindings: Option<installs::Relocation>,
    ) -> io::Result<()> {
        let plan = state.pending.take().expect("正在提交待迁移计划");
        let old = std::mem::replace(&mut state.active, plan.next);
        state.clear_error();
        if old.same_overrides(&state.active) {
            self.save(state)?;
        } else {
            self.save_active(&old, state)?;
        }
        // 只有活动索引已经切换，安装身份的新卷绑定才成为可信恢复点。
        if let Some(bindings) = bindings {
            installs::finish_relocation((&destination.data, &destination.config), bindings).map_err(metadata::unprotected)?;
        }
        // 索引提交后才整理旧目录；整理失败时完整原件继续留在原位。
        if let Err(error) = transfer::finish(source, destination, &plan.id) {
            let reason = error.to_string();
            state.save_error(io::Error::other(
                UiIssue::new("STORAGE_ARCHIVE_INCOMPLETE", format!("存储已切换，旧副本整理未完成：{reason}")).param("reason", reason),
            ));
            self.save(state)?;
        }
        Ok(())
    }
}

// 非阻塞租约争用是正常运行态；权限或文件系统错误不能当作争用忽略。
pub(super) fn try_exclusive(lease: &File) -> io::Result<bool> {
    match lease.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
        Ok(()) => Ok(true),
    }
}

fn save_index(directory: &File, state: &State) -> io::Result<()> {
    write_at(directory, FILE.as_ref(), |file| serde_json::to_writer(file, state).map_err(io::Error::other))
}

/// 启动恢复看到缺失可以创建，看到链接或其他特殊文件则必须保留现场。
pub(super) fn restorable_index(directory: &File) -> io::Result<bool> {
    match statat(directory, FILE, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(false),
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => Ok(true),
        Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidData, "拒绝替换非普通存储索引")),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn restore_index(directory: &File, state: &State, witness: Option<&str>) -> io::Result<()> {
    let check_witness = || -> io::Result<()> {
        if let Some(expected) = witness
            && index_witness(directory)? != expected
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "存储索引已变化，请重新校验"));
        }
        Ok(())
    };
    if !restorable_index(directory)? {
        check_witness()?;
        return save_index(directory, state);
    }
    // 原始索引连同 inode 留在私有目录。交换原子完成，不留下缺少活动索引的窗口。
    let backup = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .prefix("locations.before-recovery-")
        // 备份与索引留在同一父目录，原子交换不能跨卷。
        .tempdir_in(descriptor(directory))?;
    let saved = File::open(backup.path())?;
    save_index(&saved, state)?;
    directory.sync_all()?;
    check_witness()?;
    renameat_with(&saved, FILE, directory, FILE, RenameFlags::EXCHANGE)?;
    // 已发布时，绝不能由 TempDir 清理刚换出的原件。
    let _kept = backup.keep();
    saved.sync_all()?;
    directory.sync_all()
}
