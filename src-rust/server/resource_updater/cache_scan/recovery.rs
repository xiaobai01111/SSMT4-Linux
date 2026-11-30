//! 发布标记始终由原资源流程解释；成员盘点还需要目录身份或交付清单。

use super::{Scan, cache, claim, tree};
use crate::server::{
    cache_management::Reason,
    resource_updater::{game, restore},
    task_cache,
};
use std::{ffi::OsStr, fs::File, io};

const RECORDS: [(&str, Reason); 2] = [
    (cache::PUBLICATION, Reason::known("cache.reason.resourcePublicationJournalInUse", "资源清单和版本账本仍对照这份发布日志恢复")),
    (cache::RESTORE, Reason::known("cache.reason.resourceRestoreReceiptInUse", "全量恢复仍使用此目录身份凭据")),
];
pub(super) const DIRECTORIES: [(&str, Reason); 3] = [
    (cache::GAME_STAGE, Reason::known("cache.reason.resourceGameStaging", "游戏数据正在暂存或等待恢复流程检查")),
    (cache::GAME_READY, Reason::known("cache.reason.resourceGamePublicationPending", "游戏数据发布仍须从就绪点重放")),
    (cache::GAME_DONE, Reason::known("cache.reason.resourceGameRegistrationPending", "游戏数据已写入但登记恢复仍依赖发布标记")),
];

impl Scan<'_> {
    pub(super) fn recovery(&mut self) {
        // 单文件标记和游戏目录各自检查，一个坏名字不会阻断同区其他证据。
        for (name, reason) in RECORDS {
            let checked = self.record(name, self.usage, reason);
            self.report(name, checked);
        }
        for (name, reason) in DIRECTORIES {
            let checked = self.game((name, reason));
            self.report(name, checked);
        }
        self.restore();
    }

    fn report(&mut self, name: &str, checked: io::Result<()>) {
        // 坏恢复点仍阻止回收候选；其错误独立记录，其他恢复点可继续计量。
        if let Err(error) = checked {
            self.out.issues.push(format!("资源恢复 {name}：{error}"));
        }
    }

    fn restore(&mut self) {
        // 原租约只认领两个已经登记的目录 inode；同前缀目录由未知项盘点处理。
        let dirs = match restore::staged_dirs(&self.area.records) {
            Ok(dirs) => dirs,
            Err(error) => return self.report(cache::RESTORE, Err(error)),
        };
        for (name, dir) in dirs {
            let checked = self.restore_directory(&name, &dir);
            self.report(&name, checked);
        }
    }

    fn restore_directory(&mut self, name: &str, dir: &File) -> io::Result<()> {
        let path = self.area.path.join(name);
        let reason = "全量恢复目录仍受已登记的租约保护";
        // 下载阶段可以很长。锁忙时只计量租约固定的入口，不遍历正在变化的树。
        if self.disk.is_none() {
            return self.out.observe(claim(name, self.usage, format!("{reason}，正文待核实")), path, dir);
        }
        // 盘点不调用原恢复的 reap，按租约取得只读目录即可计量正文。
        let owner = claim(name, self.usage, Reason::known("cache.reason.resourceRestoreLease", reason));
        tree::walk(dir, &path, |path, file| self.out.observe(owner.clone(), path, file))
    }

    fn game(&mut self, (name, reason): (&str, Reason)) -> io::Result<()> {
        // 目录本身预留作恢复点。包有缺件时也要报告目录仍被保护。
        let opened = task_cache::local_child(&self.area.records, OsStr::new(name));
        let Some(dir) = cache::optional(opened)? else {
            return Ok(());
        };
        let path = self.area.path.join(name);
        let (checked, known) = self.game_members((name, reason.clone()), &dir);
        // 区分仅见标记和已核验交付内容，汇总原因能提示读者计量范围。
        let note = if known { reason } else { format!("{reason}，正文归属待核实").into() };
        self.out.observe(claim(name, self.usage, note), path, &dir)?;
        checked
    }

    fn game_members(&mut self, (name, reason): (&str, Reason), dir: &File) -> (io::Result<()>, bool) {
        // 暂存尚无交付凭据，忙锁也不能读取尚在变化的包正文。
        let Some(disk) = self.disk.filter(|_| name != cache::GAME_STAGE) else {
            return (Ok(()), false);
        };
        let active = task_cache::local_child(disk.root(), OsStr::new("Game"));
        // 路径下的旁文件没有业务凭据；仅交付单中的已核验成员交给此来源。
        let path = self.area.path.join(name);
        let owner = claim(name, self.usage, reason);
        let checked = active.and_then(|active| {
            game::cache_members((&active, dir), |member, file| self.out.observe(owner.clone(), path.join(member), file))
        });
        let known = checked.is_ok();
        (checked, known)
    }
}

pub(super) fn recovering(records: &File) -> io::Result<bool> {
    // 这里只查占位。损坏或被外部改动的保留名也须交给发布者判断。
    for (name, _) in RECORDS.into_iter().chain(DIRECTORIES) {
        if cache::occupied(records, name)? {
            return Ok(true);
        }
    }
    Ok(false)
}
