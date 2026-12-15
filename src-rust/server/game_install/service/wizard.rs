//! 确认页可以反复查看；令牌属于本机当前发现的 Proton，不让渲染端提供程序路径或命令。

use super::{Record, Service, installer, invalid, manifest};
use crate::server::proton::DownloadJob;
use std::{io, sync::Arc};

impl Service {
    fn awaiting(&self, id: i64) -> io::Result<Arc<Record>> {
        let state = self.lock()?;
        state.require_open()?;
        let slot = state.slot(id)?;
        if slot.record.phase != super::Control::AWAITING_INSTALLER {
            return Err(io::Error::other("游戏不在等待确认安装器的阶段"));
        }
        slot.attached(&self.root)?;
        Ok(Arc::clone(&slot.record))
    }

    pub(crate) fn details(&self, id: i64) -> io::Result<installer::Details> {
        let r = self.awaiting(id)?;
        // 扫描本机兼容层不持任务锁，也不延续上一次打开页面时的候选授权。
        installer::details(id, r.sha()?)
    }

    pub(crate) fn confirm(&self, id: i64, key: &str) -> io::Result<DownloadJob> {
        if !manifest::hex(key, 64) {
            return Err(io::Error::other("Proton 标识不是规范的 SHA-256"));
        }
        let r = self.awaiting(id)?;
        let mut started = None;
        installer::confirm((id, r.sha()?), key, |token| {
            let mut state = self.lock()?;
            state.require_open()?;
            let (slot, db) = state.editing(id)?;
            // 只有本页面所见的同一等待记录可以确认；
            // 暂停、取消或另一个窗口不能被覆写。
            if !Arc::ptr_eq(&slot.record, &r) {
                return Err(invalid());
            }
            slot.persist((&self.root, db), |r| {
                r.phase = "running_installer".into();
                r.attempt = Some(token.into());
            })?;
            started = Some(slot.public());
            self.wake.notify_all();
            Ok(())
        })?;
        // 即使极短命的向导已经退出，也返回它真实越过的 running 屏障回执。
        started.ok_or_else(invalid)
    }
}
