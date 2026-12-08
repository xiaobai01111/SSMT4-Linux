//! 独立于布局的桌面启动账本。在打开业务目录之前持久化本轮租约。
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, mkdirat, openat2};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, TryLockError},
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};

const DIRECTORY: &str = ".ssmt4-desktop-startup";
const JOURNAL: &str = "launches.json";
// 只统计未结清的启动；重试许可不降低进入救援的阈值。
const THRESHOLD: u32 = 3;
const OPEN_DIR: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);
// 账本和租约必须留在同一挂载点，不能通过链接看到另一份记录。
const LOCAL: ResolveFlags = ResolveFlags::NO_SYMLINKS.union(ResolveFlags::NO_XDEV);

pub(crate) enum Launch {
    Normal(Attempt),
    Rescue { failures: Option<u32> },
}

pub(crate) enum Outcome {
    Clean,
    Interrupted,
    Failed,
}

// 位图槽和内核锁绑定，同一启动在正常结束或被回收时只结算一次。
pub(crate) struct Attempt {
    directory: File,
    slot: u32,
    _lease: File,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    failures: u32,
    pending: u64,
}

impl Launch {
    // 账本不可验证时只能展示原因未知的救援页，不能把未知失败数当作零。
    pub(crate) fn begin(retry: bool) -> Self {
        Journal::begin(retry).unwrap_or(Self::Rescue { failures: None })
    }
}

impl Attempt {
    // 先同步本轮账本再释放槽锁，避免另一个窗口把已结清的启动当成强制退出。
    pub(crate) fn finish(self, outcome: Outcome) -> io::Result<()> {
        self.directory.lock()?;
        let mut journal = Journal::load(&self.directory)?;
        journal.collect(&self.directory, Some(self.slot))?;
        journal.pending &= !(1 << self.slot);
        match outcome {
            Outcome::Clean => journal.failures = 0,
            Outcome::Interrupted => (),
            Outcome::Failed => journal.failures = journal.failures.saturating_add(1),
        }
        let saved = journal.save(&self.directory);
        drop(self._lease);
        saved
    }
}

impl Journal {
    fn begin(retry: bool) -> io::Result<Launch> {
        let dir = directory()?;
        dir.lock()?;
        let mut journal = Self::load(&dir)?;
        // 回收、选择模式和分配槽都在同一把账本锁下，其他启动不能插入。
        let changed = journal.collect(&dir, None)?;
        // 用户确认的重试只允许本次继续，失败次数保留到正常关闭。
        if !retry && journal.failures >= THRESHOLD {
            if changed {
                journal.save(&dir)?;
            }
            return Ok(Launch::Rescue { failures: Some(journal.failures) });
        }
        // 每个在途启动占一个位元；槽满时拒绝，不能循环覆盖仍在使用的槽。
        let slot = journal.pending.trailing_ones();
        if slot == u64::BITS {
            return Err(refused());
        }
        // 先锁住槽再发布在途标记，看到该位元的进程可以立即验证其持有者。
        let lease = lease(&dir, slot, true)?;
        lease.try_lock().map_err(io::Error::from)?;
        journal.pending |= 1 << slot;
        journal.save(&dir)?;
        // 长寿命的是槽锁，不是账本锁：另一窗口可并行登记。
        dir.unlock()?;
        Ok(Launch::Normal(Attempt { directory: dir, slot, _lease: lease }))
    }

    // 不同的在途窗口各持一个内核锁。只回收已释放的租约，不解释 PID 或时间。
    fn collect(&mut self, dir: &File, own: Option<u32>) -> io::Result<bool> {
        let pending = self.pending;
        let mut other = pending;
        while other != 0 {
            let slot = other.trailing_zeros();
            let bit = 1 << slot;
            other &= !bit;
            if Some(slot) == own {
                continue;
            }
            match lease(dir, slot, false)?.try_lock() {
                Ok(()) => {
                    self.pending &= !bit;
                    self.failures = self.failures.saturating_add(1);
                }
                Err(TryLockError::WouldBlock) => (),
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
        Ok(pending != self.pending)
    }

    fn load(dir: &File) -> io::Result<Self> {
        // 缺失才视为首启。权限拒绝、替换和损坏都不能用空账本覆盖。
        let file = match open_file(dir, JOURNAL) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        // 只读取固定上限；超长或截断的记录不参与失败计数。
        file.take(128).read_to_end(&mut bytes)?;
        if bytes.len() == 128 {
            return Err(refused());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn save(&self, dir: &File) -> io::Result<()> {
        // 租约回收与计数在同一次原子发布中完成，掉电重读不会重复计算。
        let anchor = descriptor(dir);
        let mut staged = tempfile::NamedTempFile::new_in(&anchor)?;
        serde_json::to_writer(&mut staged, self)?;
        staged.as_file().sync_all()?;
        staged.persist(anchor.join(JOURNAL))?;
        dir.sync_all()
    }
}

fn directory() -> io::Result<File> {
    // 固定使用用户 HOME 下的私有兄弟目录，不读取布局、XDG 选择或数据库。
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute()).ok_or_else(refused)?;
    let home = File::from(openat2(CWD, home.canonicalize()?, OPEN_DIR, Mode::empty(), ResolveFlags::NO_SYMLINKS)?);
    let info = home.metadata()?;
    if info.uid() != rustix::process::geteuid().as_raw() || info.mode() & 0o022 != 0 {
        return Err(refused());
    }
    match mkdirat(&home, DIRECTORY, Mode::RWXU) {
        Ok(()) => home.sync_all()?,
        Err(rustix::io::Errno::EXIST) => (),
        Err(error) => return Err(error.into()),
    }
    let dir = File::from(openat2(&home, DIRECTORY, OPEN_DIR, Mode::empty(), LOCAL)?);
    private(&dir.metadata()?)?;
    Ok(dir)
}

fn lease(dir: &File, slot: u32, create: bool) -> io::Result<File> {
    // 复用已存在的槽名前重新核对文件身份；不覆盖仍可能有持有者的 inode。
    let name = format!("launch-{slot}");
    if create {
        match openat2(dir, name.as_str(), OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC, Mode::RUSR | Mode::WUSR, LOCAL) {
            Ok(fd) => return Ok(fd.into()),
            Err(rustix::io::Errno::EXIST) => (),
            Err(error) => return Err(error.into()),
        }
    }
    open_file(dir, &name)
}

fn open_file(dir: &File, name: &str) -> io::Result<File> {
    // 先用路径句柄检查权限和文件类型，避免打开替代的 FIFO 或设备。
    let pin = File::from(openat2(dir, name, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), LOCAL)?);
    let info = pin.metadata()?;
    private(&info)?;
    if !info.is_file() || info.nlink() != 1 {
        return Err(refused());
    }
    let opened = File::open(descriptor(&pin))?;
    Ok(opened)
}

fn descriptor(file: &File) -> PathBuf {
    Path::new("/proc/self/fd").join(file.as_raw_fd().to_string())
}

fn private(info: &std::fs::Metadata) -> io::Result<()> {
    if info.uid() == rustix::process::geteuid().as_raw() && info.mode() & 0o077 == 0 { Ok(()) } else { Err(refused()) }
}

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "无法验证桌面启动账本")
}
