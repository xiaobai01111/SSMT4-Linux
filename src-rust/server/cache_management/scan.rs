//! 在下载宿主持有布局租约时读取实际缓存根。一次坏记录只影响对应来源和任务。

use super::{Inventory, release::optional, snapshot::Snapshot};
use crate::server::{download, filesystem::open_existing, game_install, logging, proton, resource_updater, task_cache};
use std::time::{Instant, SystemTime};
use std::{ffi::OsStr, fs::File, io, os::unix::fs::MetadataExt, path::Path};

pub(super) fn identity(dir: &File) -> io::Result<(u64, u64, u64)> {
    let meta = dir.metadata()?;
    Ok((meta.dev(), meta.ino(), super::mount_id(dir)?))
}

// 三个任务来源借用同一次盘点的业务库连接，资源更新另有独立发布区。
type Scan = fn(&Path, i64, &mut Inventory) -> io::Result<()>;

impl Inventory {
    pub(crate) fn scan_at(data: &Path, mut progress: impl FnMut(usize)) -> io::Result<Self> {
        let root = open_existing(data)?;
        let mut found = Self::default();
        // 已存在的数据盘可以没有 cache；数据盘本身打不开则返回原始错误。
        let Some(cache) = optional(task_cache::local_child(&root, OsStr::new("cache")))? else {
            return Ok(found);
        };
        // 各来源按相同的真实缓存路径解释日志中的目标名和代次。
        found.open_catalog(data);
        let path = data.join("cache");
        found.anchor = Some(super::release::Anchor::held(&path, &root, &cache)?);
        // 前缀只是枚举入口，业务来源才有权将目录成员标记为本任务所有。
        let area = proton::cache_scan_root(&path, &mut found);
        found.scope_result("组件发布意图", area);
        // 资源锁忙或目录离线时仍继续枚举下载与安装。
        let area = resource_updater::cache_scan(&path, &mut found);
        found.scope_result("资源更新暂存", area);
        let ids = task_cache::entries(&path)?;
        for (index, id) in ids.into_iter().enumerate() {
            found.scan_task(&path, id);
            progress(index + 1);
        }
        let unseen = super::unclaimed::collect(&path, &mut found);
        found.scope_result("未登记缓存范围", unseen);
        // 名称和句柄仍须识别同一个活动根；中途换绑不能生成可清理快照。
        let current = open_existing(data)?;
        let named = task_cache::local_child(&current, OsStr::new("cache"))?;
        if identity(&root)? != identity(&current)? || identity(&cache)? != identity(&named)? {
            return Err(io::Error::other("扫描期间数据盘或缓存目录发生变化"));
        }
        Ok(found)
    }

    fn scope_result(&mut self, label: &str, result: io::Result<()>) {
        if let Err(error) = result {
            self.issues.push(format!("{label}：{error}"));
        }
    }

    fn scan_logs(&mut self) {
        let result = optional(super::release::Anchor::logs()).and_then(|opened| {
            let Some((anchor, dir)) = opened else {
                return Ok(());
            };
            // 目录锁内只盘点已知日志叶；部分结果仍须绑定本轮的原目录。
            let result = logging::cache_scan(&anchor.root, &dir, self);
            self.log_anchor = Some(anchor);
            result
        });
        self.scope_result("应用日志", result);
    }

    // 继续盘点其他任务，使单个损坏账本能够在部分成功的结果中定位。
    fn scan_task(&mut self, root: &Path, id: i64) {
        for (label, scan) in [("游戏安装", game_install::cache_scan as Scan), ("下载", download::cache_scan), ("组件", proton::cache_scan)]
        {
            if let Err(error) = scan(root, id, self) {
                self.issues.push(format!("{label}任务 {id}：{error}"));
            }
        }
    }
}

impl super::Host {
    pub(super) fn build_snapshot(&self, now: SystemTime) -> io::Result<Snapshot> {
        let run = self.lock()?;
        let id = run.id.clone();
        let reason = run.scan_reason;
        drop(run);
        // 有效数据路径从活动布局取得，未成功打开时也留下本轮开始和失败的记录。
        let started = Instant::now();
        let msg = format!("触发={reason}，扫描当前数据目录/cache、登记的外盘暂存以及固定日志目录");
        super::audit::event(&id, (crate::logging::Level::Info, "scan_started"), &msg).record();
        let outcome = self.active().and_then(|p| Snapshot::build(self.scan(&id)?, now, p.period()));
        super::audit::scanned(&id, started, &outcome);
        outcome
    }

    // 整次盘点持布局租约，只有手动扫描将任务进度发布到界面正在轮询的操作。
    pub(super) fn scan(&self, operation: &str) -> io::Result<Inventory> {
        use crate::server::filesystem::{UserDirs, locations};
        let _layout = locations::storage_session(false)?;
        let dirs = UserDirs::current()?;
        dirs.open_data_dir()?;
        let data = dirs.data_dir();
        // 恢复只处理本程序留下的单叶事务，原名已被占用等情况作为扫描缺口保留。
        let restored = recovery_issues(operation);
        let mut inventory = Inventory::scan_at(&data, |count| self.mark_processed(count))?;
        inventory.scan_logs();
        inventory.issues.extend(restored);
        super::audit::scopes(operation, &data, &inventory);
        Ok(inventory)
    }
}

/// 调用者持迁移独占租约与旧下载锁。先还原旧卷上的登记，避免复制后原 inode 无法再核对。
pub(crate) fn prepare_relocation(migration: &str) -> io::Result<()> {
    let issues = recovery_issues(migration);
    if let Some(reason) = issues.first() {
        return Err(io::Error::other(format!("缓存隔离事务仍待恢复，已保留原存储布局：{reason}")));
    }
    Ok(())
}

// 先报告恢复结论，再开始枚举。这样外盘离线导致后续扫描失败时仍会留下恢复记录。
fn recovery_issues(operation: &str) -> Vec<String> {
    let report = match super::release::recover_interrupted() {
        Ok(report) => report,
        Err(error) => {
            // 一份损坏记录不能妨碍其他来源给出占用小计。
            super::audit::problem(operation, ("recovery_failed", "CACHE_RECOVERY"), &error).record();
            return vec![format!("缓存清理恢复未完成：{error}")];
        }
    };
    if report.restored != 0 || report.completed != 0 || !report.issues.is_empty() {
        // 不把登记文件里的绝对位置写进日志，完整复核原因仅返回给本机页面。
        let text = format!("还原={} 已解绑或收尾={} 待核对={}", report.restored, report.completed, report.issues.len());
        super::audit::event(operation, (crate::logging::Level::Info, "clean_recovery"), &text).record();
    }
    report.issues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_cache_is_read_only_and_an_offline_disk_is_an_error() -> io::Result<()> {
        let data = tempfile::tempdir()?;
        let scan = Inventory::scan_at(data.path(), |_| {})?;
        assert!(scan.entries.is_empty() && scan.issues.is_empty());
        assert_eq!(std::fs::read_dir(data.path())?.count(), 0);
        assert!(Inventory::scan_at(&data.path().join("offline"), |_| {}).is_err());
        Ok(())
    }

    #[test]
    fn resource_cache_error_is_scoped_and_other_tasks_are_still_visited() -> io::Result<()> {
        let data = tempfile::tempdir()?;
        std::fs::create_dir_all(data.path().join("cache/1"))?;
        let outside = tempfile::tempdir()?;
        // 让登记目录指向盘外。资源错误应单列，宿主仍有机会盘点其他来源。
        std::os::unix::fs::symlink(outside.path(), data.path().join("cache/resource"))?;
        let mut visited = Vec::new();
        let scan = Inventory::scan_at(data.path(), |count| visited.push(count))?;
        assert_eq!(visited, [1]);
        assert!(scan.issues.iter().any(|issue| issue.contains("资源")));
        assert!(std::fs::read_dir(outside.path())?.next().is_none(), "未获准的资源目录不能被盘点修改");
        Ok(())
    }

    #[test]
    fn rejects_a_cache_link_instead_of_reading_its_target() -> io::Result<()> {
        let data = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        // 即使目标是当前用户自己的私有目录，也不能借用其内容充当活动缓存。
        std::os::unix::fs::symlink(outside.path(), data.path().join("cache"))?;
        assert!(Inventory::scan_at(data.path(), |_| {}).is_err());
        assert_eq!(std::fs::read_dir(outside.path())?.count(), 0);
        Ok(())
    }
}
