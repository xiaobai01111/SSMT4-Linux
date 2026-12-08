//! 只读盘点借用发布锁。单独的启动入口可以先请求原业务完成未决恢复。

use super::{cache, disk::Disk};
use crate::server::{
    cache_management::{Claim, Inventory, Owner, Reason, Source, Usage},
    task_cache::{self, open_business_path},
};
use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

mod bootstrap;
mod recovery;
mod release;
pub(crate) use release::{cache_release, cache_restore_candidate};
mod startup;
pub(crate) use startup::cache_recovery_ready;
#[cfg(test)]
mod tests;
mod tree;

const BUSY: &str = "资源目录或恢复区的业务锁忙";
const ROOT_UNKNOWN: &str = "活动资源根无法核实";
const BUSY_REASON: Reason = Reason::known("cache.reason.resourceBusy", BUSY);
const ROOT_UNKNOWN_REASON: Reason = Reason::known("cache.reason.resourceRootUnknown", ROOT_UNKNOWN);

// 数据目录与缓存根分别固定，子路径重开不会再经过展示目录。
struct Area {
    path: PathBuf,
    data: File,
    parent: File,
    records: File,
}

impl Area {
    fn locate(root: &Path) -> io::Result<Option<Self>> {
        let base = root.parent().ok_or_else(|| super::invalid("资源缓存缺少数据目录"))?;
        Self::locate_in(root, open_business_path(base)?)
    }

    fn locate_in(root: &Path, data: File) -> io::Result<Option<Self>> {
        let name = root.file_name().ok_or_else(|| super::invalid("资源缓存缺少目录名"))?;
        // 从数据目录逐级打开缓存，挂载和同名链接不能把扫描引入另一棵树。
        let parent = task_cache::local_child(&data, name)?;
        let folder = task_cache::local_child(&parent, OsStr::new("resource"));
        let Some(records) = cache::optional(folder)? else {
            return Ok(None);
        };
        Ok(Some(Self { path: root.join("resource"), data, parent, records }))
    }

    fn lease(&self) -> io::Result<Option<Disk>> {
        // Disk 与原业务相同，先锁活动资源根，再锁缓存。克隆句柄保留同一个缓存锚点。
        let active = task_cache::local_child(&self.data, OsStr::new("resource"))?;
        Disk::try_lock(active, self.records.try_clone()?)
    }

    fn named(&self, disk: Option<&Disk>) -> io::Result<()> {
        // 活动根可以在全量恢复中原子替换；缓存展示路径也可能被用户移走。
        let cache = still_named(&self.parent, &self.records)?;
        let active = disk.map(|held| still_named(&self.data, held.root())).transpose()?;
        if !cache || active == Some(false) {
            return Err(super::invalid("盘点期间资源根或恢复区发生变化"));
        }
        Ok(())
    }
}

fn still_named(parent: &File, held: &File) -> io::Result<bool> {
    // 用相同的打开约束复核，绑定挂载即使指向同一个 inode 也不能通过。
    let named = task_cache::local_child(parent, OsStr::new("resource"))?.metadata()?;
    let original = held.metadata()?;
    Ok((named.dev(), named.ino()) == (original.dev(), original.ino()))
}

// 忙锁和根离线仍允许报告已知标记，但缺少锁时永远不能取得释放凭据。
struct Scan<'a> {
    area: &'a Area,
    disk: Option<&'a Disk>,
    usage: Usage,
    out: &'a mut Inventory,
}

pub(crate) fn cache_scan(root: &Path, out: &mut Inventory) -> io::Result<()> {
    let Some(area) = Area::locate(root)? else {
        return Ok(());
    };
    // 整个读取期间保留真正的业务锁。锁空闲时才尝试建立释放身份。
    let lease = area.lease();
    let (disk, usage) = lock_status(&lease, out);
    // 记录本来源的起点，只撤回本次新得出的释放状态。
    let start = out.entries.len();
    let mut scan = Scan { area: &area, disk, usage, out };
    scan.recovery();
    // 候选盘点完成后再校验活动根名称，覆盖盘点时的目录换绑。
    let result = scan.bootstrap().and_then(|()| area.named(disk));
    if result.is_err() {
        protect_uncertain(&mut out.entries[start..]);
    }
    result
}

fn lock_status<'a>(lease: &'a io::Result<Option<Disk>>, out: &mut Inventory) -> (Option<&'a Disk>, Usage) {
    // 忙锁不阻塞盘点。此时只报告仍占用于业务的已知位置。
    match lease {
        Ok(Some(disk)) => (Some(disk), Usage::RecoveryRequired),
        Ok(None) => {
            out.report_issue(BUSY_REASON);
            (None, Usage::InUse)
        }
        Err(error) => {
            out.issues.push(format!("{ROOT_UNKNOWN}：{error}"));
            (None, Usage::RecoveryRequired)
        }
    }
}

fn protect_uncertain(entries: &mut [crate::server::cache_management::Observation]) {
    // 展示路径在读完后仍须指向锁定的目录。换根时本轮只能计量。
    for entry in entries.iter_mut().filter(|entry| matches!(entry.claim.usage, Usage::Released(_))) {
        // 保留测得的分配空间，后续清理无法用此快照取得授权。
        entry.claim.usage = Usage::RecoveryRequired;
        entry.claim.reason = Reason::known("cache.reason.resourceChangedDuringScan", "盘点期间无法持续确认资源目录或候选身份");
    }
}

impl Scan<'_> {
    fn record(&mut self, name: &str, usage: Usage, reason: impl Into<Reason>) -> io::Result<()> {
        // 记录损坏时也计量其本身。O_PATH 不会激活设备或随链接打开目标。
        let pinned = cache::optional(cache::pin(&self.area.records, Path::new(name)))?;
        if let Some(file) = pinned {
            self.out.observe(claim(name, usage, reason), self.area.path.join(name), &file)?;
        }
        Ok(())
    }
}

fn claim(name: &str, usage: Usage, reason: impl Into<Reason>) -> Claim {
    // 资源更新没有下载任务号，归属由资源工作区和具体业务凭据提供。
    Claim {
        owner: Owner { source: Source::ResourceUpdater, task: None, label: "资源更新".into() },
        key: format!("resource/{name}"),
        usage,
        reason: reason.into(),
    }
}
