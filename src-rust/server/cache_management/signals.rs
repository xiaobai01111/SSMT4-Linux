//! 宿主用目录租约声明本次启动已启用自动清理。独立资源助手也能报告结算，无须另开服务。
use super::Source;
use crate::{
    logging::{Event, Level},
    server::{
        filesystem::{UserDirs, open_existing},
        task_cache,
    },
};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs::File,
    fs::TryLockError,
    io,
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};

// 通知保存在配置根，避免把通知文件本身计入业务缓存。
const AREA: &str = "cache-settlements";
const SOURCES: [Source; 4] = [Source::Download, Source::GameInstall, Source::Proton, Source::ResourceUpdater];
pub(super) const POLL: Duration = Duration::from_millis(300);
const QUIET: Duration = Duration::from_millis(400);

fn mark_settlement(source: Source) -> io::Result<()> {
    // 生产者只访问现存目录，默认关闭时不会为每项任务创建标记。
    let dirs = UserDirs::current()?;
    let observed = open_existing(&dirs.config_dir())?;
    task_cache::local_child(&observed, OsStr::new(AREA))?;
    let config = dirs.open_config_root()?;
    let area = task_cache::local_child(&config, OsStr::new(AREA))?;
    match area.try_lock_shared() {
        // 无活动消费者时既不产生写入，也不会把这次结算积累到下次启动。
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => task_cache::save(&area, OsStr::new(source.name()), &()),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

pub(crate) fn settled(source: Source) {
    // 单元测试可能只替换业务目录，结算信号试验还需要明确隔离 HOME。
    #[cfg(test)]
    if std::env::var_os("SSMT4_CACHE_FIXTURE_HOME").is_none() {
        return;
    }
    if let Err(error) = mark_settlement(source)
        && error.kind() != io::ErrorKind::NotFound
    {
        Event::new(Level::Warning, ("cache_management", "settlement_failed"), "写入缓存结算通知失败")
            .with_error("CACHE_SIGNAL", &error)
            .record();
    }
}

fn directory() -> io::Result<File> {
    let dirs = UserDirs::current()?;
    let config = dirs.open_config_root()?;
    task_cache::child(&config, OsStr::new(AREA))
}

#[cfg(test)]
pub(crate) fn test_settlement_lease() -> io::Result<(std::path::PathBuf, File)> {
    // 与生产端持有相同租约，测试可直接核对各来源是否只在持久化后唤醒。
    // 测试持有真实文件锁以便另一进程检查启用状态。
    let file = directory()?;
    file.try_lock()?;
    Ok((UserDirs::current()?.config_dir().join(AREA), file))
}

type Mark = (u64, i64, i64);
fn read_marks(dir: &File) -> io::Result<[Option<Mark>; 4]> {
    let mut marks = [None; 4];
    for (slot, source) in marks.iter_mut().zip(SOURCES) {
        if let Some(file) = task_cache::open_record(dir, OsStr::new(source.name()))? {
            // 原子替换的 inode 与更改时间用于区别连续结算；从不按此时间授权删除。
            let meta = file.metadata()?;
            *slot = Some((meta.ino(), meta.ctime(), meta.ctime_nsec()));
        }
    }
    Ok(marks)
}

pub(super) struct Signals {
    dir: File,
    // 原盘上的四个快照按固定来源顺序对照，缺失文件表示没有通知。
    marks: [Option<Mark>; 4],
    // 同源的多个事件只触发一次整批检查。
    waiting: BTreeSet<Source>,
    // 用单调时钟比较静默期，调整系统时钟不会延长或提前调度。
    window: Option<(Instant, Instant)>,
}

impl Signals {
    pub fn acquire() -> io::Result<Self> {
        let dir = directory()?;
        // 先取旧基线再公布租约，之前启动遗留的通知不能绕过启动清理双开关。
        let marks = read_marks(&dir)?;
        dir.try_lock()?;
        Ok(Self { dir, marks, waiting: BTreeSet::new(), window: None })
    }

    // 空轮询仅读四个固定通知，用户文件和业务目录不参与。
    pub fn poll(&mut self) -> io::Result<BTreeSet<Source>> {
        let marks = read_marks(&self.dir)?;
        let now = Instant::now();
        for ((new, old), source) in marks.iter().zip(&self.marks).zip(SOURCES) {
            if new != old && new.is_some() {
                self.waiting.insert(source);
                self.window.get_or_insert((now, now)).1 = now;
            }
        }
        self.marks = marks;
        Ok(self.take_ready(now))
    }

    // 手动操作抢先入队时推迟自动盘点，保留已合并的全部来源。
    pub fn defer(&mut self, causes: BTreeSet<Source>) {
        self.waiting.extend(causes);
        let now = Instant::now();
        self.window = Some((now, now));
    }

    fn take_ready(&mut self, now: Instant) -> BTreeSet<Source> {
        // 连续结算合并一次，持续有任务完成时最多等待两秒。
        let ready = self
            .window
            .is_some_and(|(first, last)| now.duration_since(last) >= QUIET || now.duration_since(first) >= Duration::from_secs(2));
        if ready {
            self.window = None;
            return std::mem::take(&mut self.waiting);
        }
        BTreeSet::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    // 连续写入发生在同一安静窗口，应只交付一次。
    fn merges_two_sources_and_an_identical_settlement_into_one_wakeup() -> io::Result<()> {
        let name = concat!(module_path!(), "::merges_two_sources_and_an_identical_settlement_into_one_wakeup");
        super::super::in_test_home(name.trim_start_matches("ssmt4_linux::"), || {
            let mut watch = Signals::acquire()?;
            settled(Source::GameInstall);
            settled(Source::Download);
            settled(Source::GameInstall);
            assert!(watch.poll()?.is_empty());
            let later = Instant::now() + QUIET;
            assert_eq!(watch.take_ready(later), BTreeSet::from([Source::Download, Source::GameInstall]));
            assert!(watch.take_ready(later).is_empty());
            Ok(())
        })
    }
}
