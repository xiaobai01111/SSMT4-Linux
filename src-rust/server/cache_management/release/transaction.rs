//! 已授权的解绑先写配置日志，再移动并核对原叶。目录同步记录每次不可逆动作的先后关系。

use super::{
    journal::{Journal, Record, State, Target, invalid},
    recovery,
};
use crate::server::filesystem::{Isolation, leaf_mark};
use std::{ffi::OsStr, fs::File, io, path::Path};

pub(super) struct Transaction<'a> {
    // 宿主租约排斥重放，事务之间按独占登记的编号各自推进。
    pub journal: &'a Journal,
    pub token: &'a str,
    pub record: Record,
}

impl Transaction<'_> {
    pub fn advance(&mut self, state: State) -> io::Result<()> {
        let held = self.journal.load(self.token)?;
        if held.as_ref() != Some(&self.record) {
            return Err(invalid("解绑日志阶段或身份已变化"));
        }
        // 原子更新失败可能已经完成改名。调用者重放时直接读取磁盘，不猜测本次结果。
        let next = Record { state, ..self.record.clone() };
        self.journal.save(self.token, &next)?;
        self.record = next;
        Ok(())
    }

    pub fn finish(&self, parent: &File, isolation: Option<&Isolation<'_>>) -> io::Result<()> {
        // 新文件永远不在这里删除。隔离为空时用 rmdir，日志最后回收。
        if let Some(isolation) = isolation {
            isolation.finish()?;
        } else {
            // 进程可能刚移除隔离目录便退出，补亲历的父目录同步后才能撤下登记。
            parent.sync_all()?;
        }
        self.journal.erase(self.token, &self.record)
    }
}

pub(super) fn unlink(
    target: Target,
    (parent, lease): (&File, Option<&Journal>),
    verify: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let owned;
    let journal = match lease {
        Some(journal) => journal,
        None => {
            owned = Journal::writer()?;
            &owned
        }
    };
    let staged = Isolation::reserve(parent)?;
    let mut tx = register(journal, &staged, target)?;
    let token = tx.token;
    let path = tx.record.target.path();
    let name = leaf(&path)?;
    // 写日志或保留卷操作可耗时，最后一次核对必须直接用原句柄和原印记。
    let current = verify().and_then(|()| verify_original(&tx, parent, name));
    if let Err(error) = current {
        tx.advance(State::Aborted)?;
        tx.finish(parent, Some(&staged))?;
        return Err(error);
    }
    match move_and_discard(&mut tx, &staged, name) {
        Ok(()) => tx.finish(parent, Some(&staged)),
        Err(error) => {
            // 撤销允许同样经过掉电回放。资源原始回执在当前业务锁释放后补绑。
            Err(recovery::rollback_result(journal, token, error))
        }
    }
}

fn register<'a>(journal: &'a Journal, staged: &'a Isolation<'_>, target: Target) -> io::Result<Transaction<'a>> {
    // 随机号只用于定位登记；已被其他事务占用时连空隔离也不能与旧动作共用。
    let token = staged.token();
    let record = Record { version: 1, target, isolation: staged.identity()?, state: State::Prepared };
    if let Err(error) = journal.save(token, &record) {
        // 同号登记属于另一事务；其他发布错误只有明确未登记时才撤下空隔离。
        if error.kind() == io::ErrorKind::AlreadyExists || matches!(journal.load(token), Ok(None)) {
            staged.finish().map_err(|cleanup| io::Error::new(error.kind(), format!("{error}；空隔离未能清理：{cleanup}")))?;
        }
        return Err(error);
    }
    Ok(Transaction { journal, token, record })
}

fn verify_original(tx: &Transaction<'_>, parent: &File, name: &OsStr) -> io::Result<()> {
    // 保留的正文描述符和原目录下的名字必须同时仍指向本轮实测的物理对象。
    tx.journal.attached()?;
    if leaf_mark(parent, name)?.as_ref() == Some(&tx.record.target.stamp) {
        return Ok(());
    }
    Err(io::Error::other("业务原名已经缺失或其文件身份发生变化"))
}

fn move_and_discard(tx: &mut Transaction<'_>, staged: &Isolation<'_>, name: &OsStr) -> io::Result<()> {
    staged.take(name)?;
    let actual = staged.body()?.ok_or_else(|| invalid("移动后缺少隔离正文"))?;
    if !tx.record.target.stamp.after_rename(&actual) {
        // 这是本进程刚移入的替换物，只许无覆盖归还，绝不能按预期叶的身份解除。
        staged.restore(name)?;
        staged.sync()?;
        tx.advance(State::Aborted)?;
        return Err(io::Error::other("移动时原名已被替换，已还原移入的文件"));
    }
    staged.sync()?;
    tx.advance(State::Isolated { leaf: actual.clone() })?;
    // 解除之前保留可重放状态。即使随后系统只观察到空隔离，也不会复生旧叶。
    // 如果持久化过程中数据盘改绑，保留已隔离对象，让原卷重新在线后再处理。
    tx.record.target.open_parent()?;
    staged.discard(&actual)?;
    staged.sync()?;
    tx.advance(State::Committed)
}

pub(super) fn leaf(path: &Path) -> io::Result<&OsStr> {
    path.file_name().ok_or_else(|| invalid("隔离凭据缺少叶名"))
}
