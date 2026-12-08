//! 索引目录锁串行化计划更新和启动交接。会话租约另用目录，允许运行时保存待迁移计划。
//! 锁序为索引、布局租约、下载服务锁；在源写入完成后才确认元数据恢复点。
//! 业务启动只持布局租约，不在整个桌面会话内占用索引锁。
//! 存储索引一次发布活动选择与两根身份，不允许读者观察到混合状态。

use super::{
    Choices, FILE, INDEX, Paths, State,
    binding::{self, BoundRoot, Roots},
    check_development_layouts, defaults, directory, layout, recovery, transfer, user_dir,
};
use crate::{
    UiIssue,
    server::{
        filesystem::{descriptor, ensure_writable_mount, mount_id, published_unsynced, write_at, write_new_at},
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

// 缺失固定目录可进入只读首启判断；其他打开失败不当作未初始化。
pub(super) fn existing_optional(home: &Path) -> io::Result<Option<File>> {
    match open_directory(home) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

pub(super) fn has_index(directory: Option<&File>) -> io::Result<bool> {
    directory.map_or(Ok(false), restorable_index)
}

// 空签发标识与索引独立存放，索引丢失也不能借旧证据重新签发。
pub(super) fn remember_binding(directory: &File) -> io::Result<()> {
    match write_new_at(directory, binding::ISSUED.as_ref(), |_| Ok(())) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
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

// 文件可能在路径核对后才被替换；只解析 open_index 已固定的普通文件。
fn load(directory: &File) -> io::Result<State> {
    match open_index(directory) {
        Ok(mut file) => {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            serde_json::from_slice(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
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
        Self::at(user_dir::storage_base()?)
    }

    pub(super) fn at(home: PathBuf) -> io::Result<Self> {
        check_development_layouts(&[&defaults(&home)])?;
        let directory = directory::locked(&home)?;
        Ok(Self { home, directory })
    }

    pub(super) fn state(&self) -> io::Result<State> {
        self.check_state_mode(load(&self.directory)?)
    }

    fn check_state_mode(&self, state: State) -> io::Result<State> {
        if crate::development_resources().is_some() {
            check_development_layouts(&[&state.active.resolve(&self.home)])?;
        }
        Ok(state)
    }

    // 索引替换与目录同步复用受限根目录的持久化写入。
    pub(super) fn save(&self, state: &State) -> io::Result<()> {
        save_index(&self.directory, state)
    }

    // 签发前核对父目录、数据根和配置根，成功后才持久化签发标记。
    fn initialize(&self, state: &mut State) -> io::Result<()> {
        if state.roots.is_some() {
            return Ok(());
        }
        let paths = state.active.resolve(&self.home);
        let roots = if binding::first_use(&self.home, state, Some(&self.directory))? {
            let data = binding::open_directory("data", &paths.data)?;
            let data_root = BoundRoot::measure(&paths.data, &data, "data")?;
            let control = user_dir::open_existing_child(&data, Path::new(INDEX))?;
            if !binding::same(&self.directory, &control)? {
                return Err(binding::changed("layout", &paths.data));
            }
            let config = user_dir::open_child(&data, Path::new(user_dir::CONFIG))?;
            if mount_id(&data)? != mount_id(&config)? {
                return Err(binding::unverified("config", &paths.config, "首启配置目录不在默认挂载中"));
            }
            let config = BoundRoot::measure(&paths.config, &config, "config")?;
            Roots { data: data_root, config }
        } else {
            binding::legacy(&self.home, state, Some(&self.directory))?
                .ok_or_else(|| binding::unverified("layout", &paths.data, "没有可用于签发的原布局证据"))?
        };
        roots.open_verified(&paths, state.active.config.is_none())?;
        if !binding::same(&self.directory, &open_directory(&self.home)?)? {
            return Err(binding::changed("layout", &paths.data));
        }
        state.roots = Some(roots);
        self.save(state)?;
        remember_binding(&self.directory)
    }

    // 修改待办前如需首次签发，使用与离线迁移同一把独占租约。
    pub(super) fn initialize_for_schedule(&self, state: &mut State) -> io::Result<()> {
        if state.roots.is_none() {
            self.exclusive(|| self.initialize(state))?;
        }
        Ok(())
    }

    /// 仅发布活动选择才产生恢复点，计划、迁移错误和旧版日志选项不纳入载荷。
    pub(super) fn save_active(&self, before: (&Choices, &Roots), state: &State) -> io::Result<()> {
        let roots = state.roots.as_ref().expect("发布活动布局必须同时提交两根身份");
        let paths = state.active.resolve(&self.home);
        let previous = recovery::project(before.0, before.1)?;
        let after = recovery::project(&state.active, roots)?;
        // 损坏的固定恢复库不能补签活动根；已有独立绑定的正常业务不依赖它。
        let change = metadata::prepare_change(("layout", "active"), Some(&previous), Some(&after))?;
        let old = before.0.resolve(&self.home);
        before.1.open_verified(&old, before.0.config.is_none())?;
        if !binding::same(&self.directory, &open_directory(&self.home)?)? {
            return Err(binding::changed("layout", &paths.data));
        }
        roots.open_verified(&paths, state.active.config.is_none())?;
        let written = self.save(state);
        written.map_err(|error| self.active_save_issue(&state.active, error))?;
        // 写入成功但回读或确认失败时，提醒调用方不要重新发布同一个计划。
        if change.is_some() {
            let actual = recovery::capture_active().map_err(metadata::unprotected)?;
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

    // 启动窗口的串行化锁单独存放，等待时不用占住索引锁。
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

    #[cfg(ssmt4_database_dev)]
    pub(super) fn exclusive_writer<T>(&self, f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        self.exclusive(|| {
            self.initialize(&mut self.state()?)?;
            f()
        })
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

    // 恢复不能依赖失败的自动签发，但实际生效仍按恢复回调与独占租约判定。
    pub(super) fn recovery_session(&self, f: impl FnOnce(bool) -> io::Result<bool>) -> io::Result<File> {
        let lease = self.lease()?;
        let exclusive = try_exclusive(&lease)?;
        if exclusive && let Ok(mut state) = self.state() {
            let _ = self.initialize(&mut state);
        }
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
            self.start_writer(&lease, true)?;
        }
        // 索引锁仍由 self 持有，独占降为共享期间没有别的迁移能插入。
        lease.lock_shared()?;
        Ok(lease)
    }

    // 普通写者可建立根授权，不执行排队迁移，防止后台写者切换布局。
    pub(super) fn writer_session(&self) -> io::Result<File> {
        let lease = self.lease()?;
        self.start_writer(&lease, false)?;
        lease.lock_shared()?;
        Ok(lease)
    }

    fn start_writer(&self, lease: &File, activate: bool) -> io::Result<()> {
        let evidence = |error| binding::evidence_error("layout", &defaults(&self.home).data, error);
        let mut state = self.check_state_mode(load(&self.directory).map_err(evidence)?)?;
        let pending = activate && state.pending.is_some();
        if (state.roots.is_some() && !pending) || !try_exclusive(lease)? {
            return Ok(());
        }
        match self.initialize(&mut state) {
            Err(error) if state.roots.is_some() => Err(error),
            Err(error) if pending => {
                state.save_error(error);
                self.save(&state)
            }
            Ok(()) if pending => self.activate_offline(state),
            // 活动根未授权时仍可访问固定诊断，真正的写操作必须另外验证该根。
            _ => Ok(()),
        }
    }

    fn activate_offline(&self, mut state: State) -> io::Result<()> {
        let Some(plan) = state.pending.clone() else {
            return Ok(());
        };
        // 旧会话持有共享租约时，调用方不会进入此阶段。
        let old = state.active.resolve(&self.home);
        layout::validate_layout(&self.home, &old)?;
        let new = plan.next.resolve(&self.home);
        let Some(roots) = state.roots.clone() else {
            state.save_error(binding::unverified("layout", &old.data, "迁移源没有可信布局"));
            return self.save(&state);
        };
        let result = (|| {
            let source = roots.open_verified(&old, state.active.config.is_none())?;
            // 旧版本只改变日志位置的待办不再触碰目录。
            if old == new {
                return Ok(None);
            }
            check_development_layouts(&[&new])?;
            let request = transfer::Request {
                home: &self.home,
                old: &old,
                new: &new,
                plan: &plan,
                before: &roots,
                source: &source,
                locations: &self.directory,
            };
            request
                .migrate(|targets| {
                    state.pending.as_mut().expect("正在发布的迁移计划").targets = Some(targets);
                    self.save(&state)
                })
                .map(Some)
        })();
        match result {
            Ok(migration) => self.publish(&mut state, (&old, &new), migration),
            Err(error) => {
                state.save_error(error);
                self.save(&state)
            }
        }
    }

    fn publish(
        &self,
        state: &mut State,
        (source, destination): (&Paths, &Paths),
        migration: Option<transfer::Migration>,
    ) -> io::Result<()> {
        let plan = state.pending.take().expect("正在提交待迁移计划");
        let old = std::mem::replace(&mut state.active, plan.next);
        state.clear_error();
        let before = state.roots.as_ref().expect("迁移已核验源身份").clone();
        if let Some(migration) = &migration {
            state.roots = Some(migration.roots.clone());
        }
        if old.same_overrides(&state.active) {
            self.save(state)?;
        } else {
            self.save_active((&old, &before), state)?;
        }
        // 索引提交后才整理旧目录；整理失败时完整原件继续留在原位。
        let Some(transfer::Migration { lease: _old_service, roots, bindings }) = migration else { return Ok(()) };
        if let Some(bindings) = bindings {
            let (_data, config) = roots.open_verified(destination, state.active.config.is_none()).map_err(metadata::unprotected)?;
            installs::finish_relocation((&destination.data, &config), bindings).map_err(metadata::unprotected)?;
        }
        let published = transfer::Published { old: source, new: destination, roots: &roots, locations: &self.directory };
        if let Err(error) = published.finish(&before, &plan.id) {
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

pub(super) fn restore_index(
    directory: &File,
    state: &State,
    (witness, classify_write): (Option<&str>, impl Fn(io::Error) -> io::Error),
) -> io::Result<()> {
    // 用户确认的索引原字节必须在写入检查后仍未变化。
    let exists = restorable_index(directory)?;
    ensure_writable_mount(directory).map_err(&classify_write)?;
    let classify_initial = |error| if published_unsynced(&error) { error } else { classify_write(error) };
    if !exists {
        check_witness(directory, witness)?;
        return save_index(directory, state).map_err(classify_initial);
    }
    // 原始索引连同 inode 留在私有目录。交换原子完成，不留下缺少活动索引的窗口。
    let backup = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .prefix("locations.before-recovery-")
        // 备份与索引留在同一父目录，原子交换不能跨卷。
        .tempdir_in(descriptor(directory))
        .map_err(&classify_write)?;
    let saved = File::open(backup.path())?;
    save_index(&saved, state).map_err(&classify_write)?;
    directory.sync_all()?;
    check_witness(directory, witness)?;
    renameat_with(&saved, FILE, directory, FILE, RenameFlags::EXCHANGE).map_err(|error| classify_write(error.into()))?;
    // 已发布时，绝不能由 TempDir 清理刚换出的原件。
    let _kept = backup.keep();
    saved.sync_all()?;
    directory.sync_all()
}

fn check_witness(directory: &File, witness: Option<&str>) -> io::Result<()> {
    if let Some(expected) = witness
        && index_witness(directory)? != expected
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "存储索引已变化，请重新校验"));
    }
    Ok(())
}
