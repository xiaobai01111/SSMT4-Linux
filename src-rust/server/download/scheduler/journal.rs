//! 调度器负责排空成员并更新内存归档；磁盘确权和回收由日志层完成。

use super::{Scheduler, TransferJournal, locked};
use crate::server::download::MemberPlan;
use std::io;

impl Scheduler {
    /// 上层任务只短借当前服务连接，不另建调度器或尝试再次取得进程锁。
    pub(in super::super) fn journal(&self) -> io::Result<TransferJournal> {
        self.store.share()
    }

    pub(in super::super) fn retire_private_members(&self, frozen: &dyn MemberPlan) -> io::Result<()> {
        let db = self.journal()?;
        {
            let queue = locked(&self.queue);
            for member in db.registered_members(frozen)? {
                if queue.tasks.contains_key(&frozen.id_at(member)?) {
                    return Err(io::Error::other("私有成员的传输工人尚未排空"));
                }
            }
        }
        // 不在队列锁内执行磁盘回收；日志回调仅在释放任务锁后通知调度器。
        db.retire_private_members(frozen, |id| {
            let mut queue = locked(&self.queue);
            // 启动可能未还原已结算的父任务，不借磁盘 ID 清除其他任务。
            let was_member = queue.members.remove(&id);
            if was_member {
                queue.history.remove_entry(&id);
            }
        })
    }

    /// Core 已关闭接收并回收所有工人后才能释放日志所有权。
    pub(in super::super) fn close_journal(&self) -> io::Result<()> {
        self.store.shutdown()
    }
}
