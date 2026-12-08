//! 资源读写共用已锁定的目录句柄。读取缺失文件时保留缺失状态。

use super::manifest::{self, FULL_LIMIT, INDEX, PACKAGE};
use crate::server::filesystem::{descriptor, open_child, open_existing, write_at};
use crate::server::{config::Config, filesystem::UserDirs};
use rustix::fs::{AtFlags, Mode, OFlags, fstat, openat, statat};
use std::{
    ffi::OsStr,
    fs::{File, TryLockError},
    io::{self, Read, Write},
    path::Path,
};

// 锁与句柄绑定而不是与路径字符串绑定，防止重命名后操作另一棵树。
pub(in crate::server) struct Disk {
    root: File,
    layout: Layout,
}

// 工作树只需共享读锁；活动树另有独占缓存租约用于恢复日志。
enum Layout {
    Writable { cache: File, active: Option<Active> },
    Worktree { _config: Option<Config> },
    Observed,
}

struct Active {
    // 缓存启动核对借调用者的布局租约，通常业务由 Config 自己持有。
    _config: Option<Config>,
    data: File,
}

impl Disk {
    pub(super) fn games(&self) -> io::Result<File> {
        // 数据目录已重定位时仍以当前资源根句柄为准。
        if !matches!(self.layout, Layout::Writable { .. }) {
            return Self::open_directory(&self.root, "Game");
        }
        open_child(&self.root, Path::new("Game"))
    }

    pub(in crate::server) fn open_directory(root: &File, name: &str) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(root, name, flags, Mode::empty())?.into())
    }

    pub(super) fn existing_games(&self) -> io::Result<Option<File>> {
        match Self::open_directory(&self.root, "Game") {
            Ok(folder) => Ok(Some(folder)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn lock(root: File, cache: File) -> io::Result<Self> {
        Self::distinct(&root, &cache)?;
        // 即使用户移开活动根，不同根的持有者也不能同时变更同一份恢复记录。
        root.lock()?;
        cache.lock()?;
        Ok(Self::writable(root, cache))
    }

    // 复制的是已锁句柄，不从名称重开，避免检查到被调包的资源树。
    // 调用者持有共享锁；快照检查不写入活动树，也不推进日志。
    pub(super) fn snapshot(root: &File, cache: File) -> io::Result<Self> {
        Self::distinct(root, &cache)?;
        Ok(Self::writable(root.try_clone()?, cache))
    }

    fn writable(root: File, cache: File) -> Self {
        Self { root, layout: Layout::Writable { cache, active: None } }
    }

    pub(super) fn worktree(path: &Path, config: Option<Config>) -> io::Result<Self> {
        Self::open_worktree(path, config, File::lock_shared)
    }

    fn open_worktree(path: &Path, config: Option<Config>, lock: fn(&File) -> io::Result<()>) -> io::Result<Self> {
        let root =
            open_existing(path).map_err(|error| io::Error::new(error.kind(), format!("无法打开资源工作树 {}：{error}", path.display())))?;
        lock(&root)?;
        Ok(Self { root, layout: Layout::Worktree { _config: config } })
    }

    pub(super) fn is_worktree(&self) -> bool {
        matches!(self.layout, Layout::Worktree { .. })
    }

    pub(super) fn require_writable(&self) -> io::Result<()> {
        if !matches!(self.layout, Layout::Writable { .. }) {
            return Err(super::worktree_read_only());
        }
        Ok(())
    }

    fn distinct(root: &File, cache: &File) -> io::Result<()> {
        // 布局比较使用设备与 inode，因此同一文件系统上的其他目录不算别名。
        let (resource, records) = (fstat(root)?, fstat(cache)?);
        if (resource.st_dev, resource.st_ino) == (records.st_dev, records.st_ino) {
            return Err(super::invalid("资源目录不能同时作为恢复缓存"));
        }
        Ok(())
    }

    pub(super) fn try_lock(root: File, cache: File) -> io::Result<Option<Self>> {
        Self::distinct(&root, &cache)?;
        // 次序与业务一致，但盘点不能等待正在下载或出版资源的调用者。
        for file in [&root, &cache] {
            match file.try_lock() {
                Ok(()) => (),
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
        Ok(Some(Self::writable(root, cache)))
    }

    pub(super) fn root(&self) -> &File {
        &self.root
    }

    pub(super) fn cache(&self) -> io::Result<File> {
        match &self.layout {
            Layout::Writable { cache, .. } => cache.try_clone(),
            Layout::Worktree { .. } | Layout::Observed => Err(super::worktree_read_only()),
        }
    }

    /// 只锁定已经发布的资源，不创建目录、处理缓存日志或播种。
    pub(super) fn observe(data: &Path) -> io::Result<Self> {
        Self::observe_with(data, File::lock_shared)
    }

    // Metadata 不等待活动资源写者；下一轮扫描再核对该游戏的声明。
    pub(super) fn try_observe(data: &Path) -> io::Result<Self> {
        Self::observe_with(data, crate::server::metadata::configuration::try_read_lock)
    }

    fn observe_with(data: &Path, lock: fn(&File) -> io::Result<()>) -> io::Result<Self> {
        if let Some(path) = crate::development_resources() {
            return Self::open_worktree(path, None, lock);
        }
        let data = open_existing(data)?;
        loop {
            let root = Self::open_directory(&data, "resource")?;
            lock(&root)?;
            let disk = Self { root, layout: Layout::Observed };
            if disk.named(&data)? {
                return Ok(disk);
            }
        }
    }

    #[cfg(test)]
    pub fn current(config: Config) -> io::Result<Self> {
        Self::open_current(config, true)
    }

    pub(super) fn open_current(config: Config, wait: bool) -> io::Result<Self> {
        Self::open_current_in(config, wait, None)
    }

    pub(super) fn open_current_in(config: Config, wait: bool, data: Option<File>) -> io::Result<Self> {
        if let Some(path) = crate::development_resources() {
            let lock = if wait { File::lock_shared } else { crate::server::metadata::configuration::try_read_lock };
            return Self::open_worktree(path, Some(config), lock);
        }
        let data = match data {
            Some(data) => data,
            None => UserDirs::current()?.open_data_dir()?,
        };
        Self::open_active(config, wait, data)
    }

    // 此时已固定主数据根；重试只重开资源名，不重新解析布局。
    fn open_active(config: Config, wait: bool, data: File) -> io::Result<Self> {
        let cache = crate::server::task_cache::child(&data, OsStr::new("cache"))?;
        loop {
            let root = open_child(&data, Path::new("resource"))?;
            let records = crate::server::task_cache::child(&cache, OsStr::new("resource"))?;
            // 窗口启动只尝试拿锁，不能在复查之后又阻塞在同一资源目录或恢复缓存上。
            let disk = if wait { Self::lock(root, records)? } else { Self::try_lock(root, records)?.ok_or(io::ErrorKind::WouldBlock)? };
            // 等锁期间全量重建可能原子替换根。只把仍有活动名字的 inode 交给业务层。
            if disk.named(&data)? {
                return Ok(disk.with_data(data, Some(config)));
            }
        }
    }

    pub(super) fn with_data(mut self, data: File, config: Option<Config>) -> Self {
        // 数据根随恢复操作一并传递，不由资源树的展示路径反查工作目录。
        // 恢复接管需要同步活动名字的真实父目录。已固定的根、恢复区锁仍由 Disk 持有。
        let Layout::Writable { active, .. } = &mut self.layout else {
            unreachable!("工作树没有活动布局");
        };
        *active = Some(Active { _config: config, data });
        self
    }

    pub(super) fn named(&self, data: &File) -> io::Result<bool> {
        // 网络下载期间用户仍可移动目录，发布前再次核对目标是否仍是锁住的 inode。
        let held = fstat(&self.root)?;
        let named = match statat(data, "resource", AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => return Ok(false),
            result => result?,
        };
        Ok((held.st_dev, held.st_ino) == (named.st_dev, named.st_ino))
    }

    /// 父目录句柄和布局租约一同固定；暂存树不能用展示路径猜测发布位置。
    pub(super) fn data(&self) -> io::Result<&File> {
        match &self.layout {
            Layout::Writable { active: Some(active), .. } => Ok(&active.data),
            Layout::Writable { active: None, .. } => Err(super::invalid("暂存资源目录没有活动布局")),
            Layout::Worktree { .. } | Layout::Observed => Err(super::worktree_read_only()),
        }
    }

    pub(super) fn inherit_layout(&mut self, previous: &mut Self) {
        // 接管活动布局和它已独占的恢复区；暂存树的私有恢复区不发布到最终目录。
        let (Layout::Writable { cache, active }, Layout::Writable { cache: previous_cache, active: previous_active }) =
            (&mut self.layout, &mut previous.layout)
        else {
            unreachable!("工作树不能参与资源布局接管");
        };
        std::mem::swap(cache, previous_cache);
        *active = previous_active.take();
    }

    pub(super) fn is_empty(&self) -> io::Result<bool> {
        // 隐藏文件和未知文件也属于用户。枚举失败不能推断为空目录。
        let mut entries = std::fs::read_dir(descriptor(&self.root))?;
        Ok(entries.next().transpose()?.is_none())
    }

    pub(super) fn sync_root_name(&self) -> io::Result<()> {
        // 若进程死在全树改名与父目录同步之间，重启接管前补同步活动名字。
        self.require_writable()?;
        if let Layout::Writable { active: Some(active), .. } = &self.layout {
            active.data.sync_all()?;
        }
        Ok(())
    }

    pub(in crate::server) fn parent_at<'a>(root: &File, path: &'a str, create: bool) -> io::Result<(File, &'a OsStr)> {
        // 两个控制清单和独立程序来源是例外，其余路径必须是正式子清单。
        if !matches!(path, PACKAGE | INDEX | "SSMT4-Linux/sources.toml") {
            manifest::child_id(path)?;
        }
        let (folder, name) = path.split_once('/').ok_or_else(|| super::invalid("资源路径缺少目录"))?;
        let directory = if create { open_child(root, Path::new(folder))? } else { Self::open_directory(root, folder)? };
        Ok((directory, OsStr::new(name)))
    }

    pub(super) fn open_file(&self, path: &str) -> io::Result<(File, File)> {
        Self::open_file_at(&self.root, path)
    }

    fn open_file_at(root: &File, path: &str) -> io::Result<(File, File)> {
        let (parent, name) = Self::parent_at(root, path, false)?;
        // O_PATH 先判断普通文件，链接、设备和 FIFO 都不能作为清单。
        let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let pinned = File::from(openat(&parent, name, flags, Mode::empty())?);
        if !pinned.metadata()?.is_file() {
            return Err(super::invalid(format!("{path} 必须为普通文件")));
        }
        let file = File::open(descriptor(&pinned))?;
        Ok((parent, file))
    }

    pub fn read_bytes(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        Self::read_at(&self.root, path)
    }

    pub(in crate::server) fn read_at(root: &File, path: &str) -> io::Result<Option<Vec<u8>>> {
        let file = match Self::open_file_at(root, path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?.1,
        };
        // 即使在读取期间文件增长，也只为探测溢出多取一个字节。
        let mut bytes = Vec::new();
        file.take(FULL_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        manifest::check_size(&bytes)?;
        Ok(Some(bytes))
    }

    pub fn manifests(&self) -> io::Result<Vec<String>> {
        Self::manifests_at(&self.root)
    }

    pub(in crate::server) fn manifests_at(root: &File) -> io::Result<Vec<String>> {
        // 针对已持有的根目录枚举，活动目录列表不会经过可重定向的展示路径。
        let paths = crate::distribution::manifests(&descriptor(root))?;
        Ok(manifest::discovered(paths.iter().map(String::as_str)))
    }

    pub fn replace(&self, path: &str, bytes: &[u8]) -> io::Result<()> {
        self.require_writable()?;
        // 大小校验先于创建目录，错误候选不会留下新的资源路径。
        manifest::check_size(bytes)?;
        let (parent, name) = Self::parent_at(&self.root, path, true)?;
        write_at(&parent, name, |file| {
            file.write_all(bytes)?;
            // 生产发布由 Filesystem 同步，测试在同一暂存文件同步后可立即终止进程。
            #[cfg(test)]
            {
                file.sync_all()?;
                super::recovery::probe::staged(path)?;
            }
            Ok(())
        })?;
        self.root.sync_all()
    }

    pub fn sync_published(&self, path: &str) -> io::Result<()> {
        self.require_writable()?;
        // 恢复进程可能看见已经改名但尚未同步的名字。再同步后才能推进文件日志阶段。
        let (parent, file) = self.open_file(path)?;
        file.sync_all()?;
        parent.sync_all()?;
        self.root.sync_all()
    }
}
