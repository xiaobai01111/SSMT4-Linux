//! 同一个归属判定供统计、手动确认和容量策略使用；路径只用于宿主重新定位。

mod audit;
mod auto_status;
mod automatic;
mod catalog;
mod clean;
mod game_batch;
mod quota;
mod release;
mod results;
pub(crate) use release::Release;
mod host;
mod parallel;
mod policy;
mod preview;
mod protocol;
pub(crate) use host::Host;
#[cfg(test)]
mod integration_tests;
#[cfg(test)]
pub(crate) use integration_tests::in_test_home;
mod run;
mod signals;
mod startup;
pub(crate) use signals::settled;
#[cfg(test)]
pub(crate) use signals::test_settlement_lease;
mod scan;
pub(crate) use scan::prepare_relocation;
mod snapshot;
mod unclaimed;

use crate::server::filesystem::{FileMark, mount_id};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fs::File,
    io,
    path::PathBuf,
    time::{Duration, SystemTime},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
// 未知项不属于任何分类；日志单列，不参与未指定分类的缓存清理。
pub(crate) enum Source {
    Download,
    GameInstall,
    Proton,
    ResourceUpdater,
    Logs,
}

impl Source {
    // 固定顺序同枚举判别值；路径不得取自任务参数或界面文案。
    fn name(self) -> &'static str {
        ["download", "game_install", "proton", "resource_updater", "logs"][self as usize]
    }

    // 缺省范围保留原有缓存与未知项视图，只有显式选择 Logs 才能取得日志授权。
    fn in_scope(actual: Option<Self>, scope: Option<Self>) -> bool {
        scope.map_or(actual != Some(Self::Logs), |source| actual == Some(source))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Deserialize, Serialize)]
// 次序由宽到严，合并引用时保留限制更严的一项。
pub(crate) enum State {
    Safe,
    Retained,
    InUse,
    RecoveryRequired,
    Unknown,
}

impl State {
    // 时间不足只影响自动清理资格；业务占用不能由用户确认覆盖。
    pub(crate) fn selectable(self) -> bool {
        matches!(self, Self::Safe | Self::Retained)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
// 释放时间由生产者的终态记录提供，旧记录缺少时间也可以明确已释放。
pub(crate) enum Usage {
    Released(Option<SystemTime>),
    InUse,
    RecoveryRequired,
    Unknown,
}

impl Usage {
    // 两个时间中取较晚者；时钟回拨与恰好到期均保留。
    pub(crate) fn state(self, modified: SystemTime, now: SystemTime, retention: Duration) -> State {
        match self {
            Self::Released(Some(end)) if now.duration_since(end.max(modified)).is_ok_and(|age| age > retention) => State::Safe,
            Self::Released(_) => State::Retained,
            Self::InUse => State::InUse,
            Self::RecoveryRequired => State::RecoveryRequired,
            Self::Unknown => State::Unknown,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Owner {
    pub source: Source,
    // 资源更新和某些根级发布意图没有下载中心父号。
    pub task: Option<i64>,
    pub label: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
// 原文用于诊断；可选业务键由前端翻译，不能替代或改写原文。
pub(crate) struct Reason {
    raw: Cow<'static, str>,
    pub code: Option<&'static str>,
}

impl Reason {
    pub(crate) const fn known(code: &'static str, raw: &'static str) -> Self {
        Self { raw: Cow::Borrowed(raw), code: Some(code) }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.raw
    }
}

impl From<&str> for Reason {
    fn from(raw: &str) -> Self {
        raw.to_owned().into()
    }
}

impl From<String> for Reason {
    fn from(raw: String) -> Self {
        Self { raw: Cow::Owned(raw), code: None }
    }
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.raw)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Claim {
    pub owner: Owner,
    // 同一任务重建文件或转入新代时应使用新的业务凭据。
    pub key: String,
    pub usage: Usage,
    pub reason: Reason,
}

#[derive(Clone, Debug, Eq, PartialEq)]
// 设备和 inode 区别跨卷重号，ctime 辅助发现写入及链接数的变化。
pub(crate) struct Stamp {
    pub device: u64,
    pub inode: u64,
    // bind mount 可共享设备号，删除前还须核对挂载身份。
    pub mount: u64,
    pub links: u64,
    pub allocated: u64,
    // 目录本身的分配块计入占用，文件数只统计叶。
    pub directory: bool,
    pub modified: SystemTime,
    pub changed: (i64, i64),
}

impl Stamp {
    // 用实际分配块计量稀疏文件。算术溢出上报扫描问题。
    pub(crate) fn capture(file: &File) -> io::Result<Self> {
        let (mark, modified) = FileMark::measured(file)?;
        Ok(Self::from_mark(&mark, modified))
    }

    // 扫描与删除前的复核使用同一组 inode、挂载和时间字段，避免校验标准漂移。
    fn from_mark(mark: &FileMark, modified: SystemTime) -> Self {
        let (device, inode, mount) = mark.identity;
        Self {
            device,
            inode,
            mount,
            links: mark.links,
            allocated: mark.allocated,
            directory: mark.directory,
            modified,
            changed: mark.changed,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
// 名称供所属模块找回候选，单独持有名称不能获得删除权。
pub(crate) struct Observation {
    pub claim: Claim,
    pub path: PathBuf,
    pub stamp: Stamp,
}

// 没有业务凭据的观察只能统计，不产生可用于操作的业务键。
pub(crate) struct Unclaimed {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub reason: Reason,
}

#[derive(Default)]
pub(crate) struct Inventory {
    pub entries: Vec<Observation>,
    // 已验证的任务目录允许盘点其直接子项，但目录身份不是任何文件的删除凭据。
    pub task_directories: Vec<(PathBuf, Stamp)>,
    // 扫描开始和结束均核对的活动目录身份，保留到本轮清理。
    anchor: Option<release::Anchor>,
    // 日志根可独立于数据卷迁移，不能借用数据根的锚点复核。
    log_anchor: Option<release::Anchor>,
    // 未登记文件与已证明的引用在物理空间汇总时才合并。
    pub unclaimed: Vec<Unclaimed>,
    // 问题随已成功的来源一起返回；断开的磁盘不会被换算为零。
    pub issues: Vec<String>,
    // 稀疏记录本地化键，序号仍对应完整的问题原文列表。
    issue_codes: Vec<(usize, &'static str)>,
    catalog: Option<catalog::Catalog>,
    // 在某个来源实际需要库凭据之前不要把数据库错误传播给其他任务。
    catalog_issue: Option<String>,
}

impl Inventory {
    pub(crate) fn report_issue(&mut self, reason: Reason) {
        if let Some(code) = reason.code {
            self.issue_codes.push((self.issues.len(), code));
        }
        self.issues.push(reason.raw.into_owned());
    }

    // 调用方先固定文件句柄，再提交与该物理对象绑定的业务证明。
    pub(crate) fn observe(&mut self, claim: Claim, path: PathBuf, held: &File) -> io::Result<()> {
        self.entries.push(Observation { claim, path, stamp: Stamp::capture(held)? });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn classifies_all_states_and_keeps_exact_boundary() {
        let period = Duration::from_secs(30 * 86400);
        let now = UNIX_EPOCH + period + Duration::from_secs(3);
        let end = now - period;
        let state = |usage: Usage, mtime| usage.state(mtime, now, period);
        assert_eq!(state(Usage::Released(Some(end)), UNIX_EPOCH), State::Retained);
        assert_eq!(state(Usage::Released(Some(UNIX_EPOCH)), end), State::Retained);
        assert_eq!(state(Usage::Released(Some(UNIX_EPOCH)), UNIX_EPOCH), State::Safe);
        assert_eq!(state(Usage::Released(None), UNIX_EPOCH), State::Retained);
        for (usage, expected) in
            [(Usage::InUse, State::InUse), (Usage::RecoveryRequired, State::RecoveryRequired), (Usage::Unknown, State::Unknown)]
        {
            assert_eq!(state(usage, UNIX_EPOCH), expected);
            assert!(!expected.selectable());
        }
        assert!(State::Safe.selectable() && State::Retained.selectable());
    }
}
