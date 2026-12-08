//! 执行业务模块须持有原来的锁，再用本轮扫描锚和它刚读取的凭据授权一个叶子。
use super::{Inventory, Observation, Stamp, State, scan::identity};
use crate::UiIssue;
use crate::server::{
    filesystem::{FileMark, UserDirs, open_existing, open_fixed_logs},
    task_cache,
};
use std::{
    ffi::OsStr,
    fs::File,
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

mod batched;
mod journal;
mod recovery;
mod transaction;
pub(super) use batched::{Candidate, delete_batch};
pub(super) use journal::Journal;
pub(super) use journal::Target as BatchTarget;
pub(super) use recovery::recover_interrupted;
#[cfg(test)]
mod batch_tests;
#[cfg(test)]
mod tests;

// 仅把明确缺失的目录或记录当作空；权限、挂载和其他 I/O 失败必须上报。
pub(super) fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Anchor {
    pub root: PathBuf,
    // 挂载编号覆盖同设备不同 bind mount 的情况。
    data: (u64, u64, u64),
    cache: (u64, u64, u64),
}

impl Anchor {
    // 保存目录身份而非目录的时间戳，正常新增其他任务不影响锚。
    pub(super) fn held(path: &Path, data: &File, cache: &File) -> io::Result<Self> {
        Ok(Self { root: path.into(), data: identity(data)?, cache: identity(cache)? })
    }

    pub(super) fn logs() -> io::Result<(Self, File)> {
        let (path, data, logs) = open_fixed_logs(false)?;
        Ok((Self::held(&path, &data, &logs)?, logs))
    }

    // 查询活动目录只读，不在离线设备上创建一个同名空缓存。
    fn current(root: &Path) -> io::Result<Self> {
        // 日志不随数据目录迁移；重放也必须从固定位置核对两个目录的身份。
        if root.ends_with("logs") {
            let (anchor, _) = Self::logs()?;
            return if anchor.root == root { Ok(anchor) } else { Err(io::Error::other("固定日志目录发生变化")) };
        }
        let dirs = UserDirs::current()?;
        let data = dirs.data_dir();
        if data.join("cache") != root {
            return Err(io::Error::other(UiIssue::new("cache.reason.activeDataChanged", "活动数据目录发生变化")));
        }
        // 从已固定的数据目录逐层进入，cache 本身禁止跨挂载。
        let held = dirs.open_data_dir()?;
        let cache = task_cache::local_child(&held, OsStr::new("cache"))?;
        Self::held(root, &held, &cache)
    }
}

pub(crate) struct Release<'a> {
    // 来源用原业务标识定位日志，以锁内读取的新记录决定资格。
    pub expected: &'a Observation,
    anchor: Anchor,
    retention: Duration,
    allow_retained: bool,
    // 并行清理共享宿主的目录租约；串行执行仍在叶级取得租约。
    journal: Option<&'a Journal>,
}

impl<'a> Release<'a> {
    pub(super) fn new(
        expected: &'a Observation,
        anchor: &Anchor,
        (retention, allow_retained, journal): (Duration, bool, Option<&'a Journal>),
    ) -> Self {
        Self { expected, anchor: anchor.clone(), retention, allow_retained, journal }
    }
    // 测试与生产执行共用目录核对，只缩短夹具的保留期。
    #[cfg(test)]
    pub(crate) fn for_test(root: &Path, expected: &'a Observation, allow_retained: bool) -> io::Result<Self> {
        Ok(Self::new(expected, &Anchor::current(root)?, (Duration::ZERO, allow_retained, None)))
    }

    // 跨阶段对照根身份，使扫描前后两次装载同一路径也能区分。
    pub(crate) fn check_root(&self, root: &Path) -> io::Result<()> {
        if Anchor::current(root)? != self.anchor {
            return Err(io::Error::other(UiIssue::new("cache.reason.rootOrMountChanged", "扫描后的数据根或缓存挂载已经变化")));
        }
        Ok(())
    }

    pub(crate) fn inventory(&self, root: &Path) -> io::Result<Inventory> {
        self.check_root(root)?;
        let mut found = Inventory::default();
        // 普通下载允许没有安装数据库；需要该库的来源自己核对读取结果。
        let data = root.parent().ok_or_else(|| io::Error::other(UiIssue::new("cache.reason.rootParentMissing", "缓存根缺少活动父目录")))?;
        found.open_catalog(data);
        Ok(found)
    }

    pub(crate) fn find<'b>(&self, found: &'b Inventory) -> io::Result<&'b Observation> {
        // 业务来源的盘点失败可能漏掉新的引用，不能继续解绑。
        if !found.issues.is_empty() {
            return Err(io::Error::other(UiIssue::new("cache.reason.verificationIncomplete", "所属业务复核未完整完成")));
        }
        let previous = self.expected;
        // 显示名称可以变化，任务、凭据、路径及完整文件身份必须全都相符。
        let fresh = found.entries.iter().find(|entry| {
            entry.path == previous.path
                && entry.claim.key == previous.claim.key
                && entry.claim.owner.source == previous.claim.owner.source
                && entry.claim.owner.task == previous.claim.owner.task
        });
        let fresh = fresh.ok_or_else(|| io::Error::other(UiIssue::new("cache.reason.ownershipChanged", "业务归属或引用已变化")))?;
        self.approve(fresh)?;
        Ok(fresh)
    }

    fn approve(&self, fresh: &Observation) -> io::Result<()> {
        if fresh.stamp != self.expected.stamp {
            return Err(io::Error::other(UiIssue::new("cache.reason.fileChangedSinceScan", "文件在扫描后被替换或修改")));
        }
        // 保留期或业务占用只能收紧原来已预览的释放资格。
        let state = fresh.claim.usage.state(fresh.stamp.modified, SystemTime::now(), self.retention);
        if state == State::Safe || (state == State::Retained && self.allow_retained) {
            return Ok(());
        }
        let reason = &fresh.claim.reason;
        let issue =
            UiIssue::new("cache.reason.keptAfterVerification", format!("业务复核要求保留：{reason}")).param("reason", reason.to_string());
        Err(io::Error::other(match reason.code {
            Some(code) => issue.param("detailCode", code.into()),
            None => issue,
        }))
    }

    pub(crate) fn unlink(&self, fresh: &Observation, parent: &File, held: &File) -> io::Result<bool> {
        // 单项事务和批量事务从同一组业务印记派生原叶授权。
        let target = self.batch_target(fresh, parent, held)?;
        let (identity, stamp) = (target.parent(), target.stamp.clone());
        let verify = || self.verify_leaf(fresh, held, (identity, &stamp));
        transaction::unlink(target, (parent, self.journal), verify)?;
        Ok(true)
    }

    pub(super) fn batch_target(&self, fresh: &Observation, parent: &File, held: &File) -> io::Result<BatchTarget> {
        // 批量写日志可能耗时，之后还要重新检查正文和目录，不把这份印记当作新的扫描。
        self.approve(fresh)?;
        let stamp = pinned_mark(held, &self.expected.stamp)?;
        let parent_mark = identity(parent)?;
        self.verify_leaf(fresh, held, (parent_mark, &stamp))?;
        Ok(journal::Target::authorized(self, parent_mark, stamp))
    }

    fn verify_leaf(&self, fresh: &Observation, held: &File, (parent_mark, stamp): ((u64, u64, u64), &FileMark)) -> io::Result<()> {
        // 外部下载目标旁的目录也须仍与已固定的业务父句柄相符。
        // 路径不会经过前端授权，来源持锁复核后仍只引用这一个原目录。
        let named_parent =
            fresh.path.parent().ok_or_else(|| io::Error::other(UiIssue::new("cache.reason.fileParentMissing", "缓存文件缺少父目录")))?;
        self.check_root(&self.anchor.root)?;
        if identity(&open_existing(named_parent)?)? != parent_mark || FileMark::capture(held)? != *stamp {
            return Err(io::Error::other(UiIssue::new("cache.reason.parentOrFileChanged", "业务父目录或原文件在解绑前发生变化")));
        }
        Ok(())
    }
}

fn pinned_mark(held: &File, expected: &Stamp) -> io::Result<FileMark> {
    let (mark, modified) = FileMark::measured(held)?;
    // 业务印记和隔离需要的正文属性来自同一次元数据读取，隔离层不自行刷新预期值。
    let measured = Stamp::from_mark(&mark, modified);
    if measured != *expected || !mark.ordinary_leaf() {
        return Err(io::Error::other(UiIssue::new("cache.reason.fileIdentityChanged", "解绑前文件身份发生变化")));
    }
    Ok(mark)
}
