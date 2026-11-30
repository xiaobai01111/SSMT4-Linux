//! 一个物理对象可能由多个任务报告。保留所有凭据供执行时重新核对。
use super::super::{Claim, Observation, Reason, Source, Stamp, State, Unclaimed, Usage};
use crate::server::game_install::layout::MEDIA;
use std::{
    ffi::OsStr,
    path::PathBuf,
    time::{Duration, SystemTime},
};

pub(super) type GroupKey = (Option<Source>, Option<i64>);

pub(in crate::server::cache_management) struct Item {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub state: State,
    pub reason: Reason,
    // 零份凭据只能保留；多份凭据全部通过复核才可操作。
    pub claims: Vec<Claim>,
}

impl Item {
    // 资格在盘点时固定，前端轮询和翻页共用同一个保留期边界。
    pub(super) fn known(entry: Observation, now: SystemTime, period: Duration) -> Self {
        let Observation { claim, path, stamp } = entry;
        let state = claim.usage.state(stamp.modified, now, period);
        let reason = if matches!(claim.usage, Usage::Released(None)) {
            Reason::known("cache.reason.releasedWithoutSettlementTime", "已确认释放，缺少可靠的结算时间")
        } else {
            claim.reason.clone()
        };
        Self { path, stamp, state, reason, claims: vec![claim] }
    }

    // 未归属的文件没有任务号，按保留原因单独展示。
    pub(super) fn unknown(entry: Unclaimed) -> Self {
        Self { path: entry.path, stamp: entry.stamp, state: State::Unknown, reason: entry.reason, claims: Vec::new() }
    }

    // 物理文件只归入一个显示组。优先使用游戏或组件父任务的名称。
    pub(in crate::server::cache_management) fn group(&self) -> GroupKey {
        self.claims.first().map(|c| (Some(c.owner.source), c.owner.task)).unwrap_or_default()
    }

    pub(super) fn label(&self) -> &str {
        self.claims.first().map_or("未知归属", |c| c.owner.label.as_str())
    }

    pub(super) fn merge(&mut self, mut other: Self) {
        // 同一文件的任一凭据仍受保护时，后来的释放回执不能放宽其资格。
        if other.state > self.state {
            self.state = other.state;
            self.reason = other.reason;
        }
        if self.stamp != other.stamp {
            self.hold(Reason::known("cache.reason.changedDuringScan", "盘点期间物理文件或挂载状态发生变化"));
        } else if self.path != other.path && self.state.selectable() {
            self.hold(Reason::known("cache.reason.multiplePaths", "同一物理文件存在多个路径引用"));
        }
        // 先后枚举到的次序不应改变硬链接在列表中显示的名字。
        self.path = std::mem::take(&mut self.path).min(other.path);
        self.claims.append(&mut other.claims);
    }

    pub(super) fn finish(&mut self) {
        self.claims.sort_by_key(|c| (c.owner.source == Source::Download, c.owner.source, c.owner.task));
        self.claims.dedup();
        // 多份独立的凭据无法在同一业务锁下授予解绑权，摘要与按钮都应反映执行能力。
        if self.claims.len() > 1 && self.state.selectable() {
            self.hold(Reason::known("cache.reason.conflictingClaims", "多个业务凭据无法在同一次复核中确认"));
        }
        // 未观察到的硬链接也可能在用户安装目录中。链接数不是可释放空间。
        if self.shared() && self.state.selectable() {
            self.hold(Reason::known("cache.reason.unreleasedHardLinks", "文件仍有其他硬链接，无法确认全部引用已经释放"));
        }
    }

    // 目录的链接数包含子目录返回父级的条目，不代表多个正文副本。
    pub(super) fn shared(&self) -> bool {
        !self.stamp.directory && self.stamp.links > 1
    }

    fn hold(&mut self, reason: Reason) {
        self.state = State::Unknown;
        self.reason = reason;
    }

    pub(super) fn name(&self) -> &OsStr {
        self.path.file_name().unwrap_or_default()
    }

    // Sophon 在游戏介质根使用压缩块 MD5 作叶名；不能把候选树的压缩文件算作下载块。
    pub(super) fn display_name_key(&self, source: Option<Source>) -> Option<&OsStr> {
        let name = self.name();
        let block = source == Some(Source::GameInstall)
            && !self.stamp.directory
            && self.path.parent().is_some_and(|parent| parent.ends_with(MEDIA))
            && name.as_encoded_bytes().strip_suffix(b".zst").is_some_and(|stem| stem.len() == 32 && stem.iter().all(u8::is_ascii_hexdigit));
        (!block).then_some(name)
    }

    // 采用已分配块作为估算上界；同一卷的共享数据块仍可能缩小真实释放量。
    pub(in crate::server::cache_management) fn estimate(&self) -> u64 {
        self.estimate_allocated(self.stamp.allocated)
    }

    fn estimate_allocated(&self, allocated: u64) -> u64 {
        if self.state.selectable() { allocated } else { 0 }
    }
    // 分组编号取该组在稳定排序中的第一项，界面可在不同页复用。
    pub(super) fn row(&self, row: &super::DisplayRow, size: &super::totals::Size) -> serde_json::Value {
        let group = self.group();
        let name = self.name().to_string_lossy();
        let task = group.1.map(|id| id.to_string());
        // 操作只引用当前快照的编号，界面不能借同名文件构造删除路径。
        let mut value = serde_json::json!({"id":row.first.to_string(),"source":group.0,"taskId":task,"label":self.label(),"name":name,
            "groupId":format!("g{}",size.first),"groupFiles":size.files,"groupAllocated":size.allocated.to_string(),
            "state":self.state,"selectable":self.state.selectable(),"reason":self.reason.as_str(),
            "count":row.count,"allocated":row.allocated.to_string(),"estimated":self.estimate_allocated(row.allocated).to_string(),
            "orphaned":group.0 != Some(Source::Logs) && self.state.selectable() && !self.stamp.directory,
            "shared":self.shared(),"directory":self.stamp.directory,"gameDownloadBlock":row.game_download_block});
        if let Some(code) = self.reason.code {
            value["reasonCode"] = code.into();
        }
        value
    }
}
