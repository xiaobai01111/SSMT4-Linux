//! 重放只无覆盖还原同一物理叶，或结清已解除的登记。恢复不尝试解绑隔离正文。
//! 活动布局由宿主或迁移器固定。任一损坏交易独立上报，同卷或其他卷的记录继续处理。

use super::{
    journal::{Journal, Record, State, invalid},
    transaction::{Transaction, leaf},
};
use crate::server::{
    cache_management::Inventory,
    filesystem::{FileMark, Isolation, leaf_mark},
    resource_updater,
};
use std::{fs::File, io};

#[derive(Default)]
pub(in crate::server::cache_management) struct RecoveryReport {
    // 只统计结平后可重复核对的动作；尚待资源补绑或占名冲突不会冒充已完成。
    pub restored: usize,
    pub completed: usize,
    pub issues: Vec<String>,
}

enum Outcome {
    Restored,
    Completed,
    Aborted,
    // 只用于同步回退时仍持有资源锁的调用者，异步重放会继续补绑凭据。
    Waiting,
}

pub(in crate::server::cache_management) fn recover_interrupted() -> io::Result<RecoveryReport> {
    let mut report = RecoveryReport::default();
    // 老安装或尚无清理记录时不创建目录，也不触发任何业务流程。
    let Some(journal) = Journal::current(false)? else {
        return Ok(report);
    };
    for token in journal.tokens()? {
        // 编号来自本地专用目录，错误不拼入原下载目标的路径或网络凭据。
        match recover_saved(&journal, &token, true) {
            Ok(Outcome::Restored) => report.restored += 1,
            Ok(Outcome::Completed) => report.completed += 1,
            Ok(_) => (),
            Err(error) => report.issues.push(format!("缓存隔离事务 {token}：{error}")),
        }
    }
    Ok(report)
}

pub(super) fn rollback_result(journal: &Journal, token: &str, original: io::Error) -> io::Error {
    // 解绑调用者仍持业务锁；及时尝试还原，只把必须重新取得业务锁的凭据交回宿主。
    match recover_saved(journal, token, false) {
        Ok(_) => original,
        Err(error) => io::Error::new(original.kind(), format!("{original}；已保留隔离登记：{error}")),
    }
}

fn recover_saved(journal: &Journal, token: &str, rebind: bool) -> io::Result<Outcome> {
    // 列表来自持有的目录句柄。动正文前仍要确认这一目录在当前布局没有被换下。
    journal.attached()?;
    let Some(record) = journal.load(token)? else {
        return Ok(Outcome::Aborted);
    };
    let parent = record.target.open_parent()?;
    // 异步还原与日志写者的轮转串行；同步回退已经持有调用方的目录锁。
    if rebind && record.target.authority.source == "logs" {
        parent.lock()?;
    }
    let mut tx = Transaction { journal, token, record };
    let staged = Isolation::reopen(&parent, token, tx.record.isolation)?;
    // 非终态至少需要原隔离目录。阶段落后时以固定目录内已核对的正文观察纠正。
    if !terminal(&tx.record.state) {
        let open = staged.as_ref().ok_or_else(|| invalid("原隔离目录缺失，保留日志等待核对"))?;
        restore_phase(&mut tx, (&parent, open))?;
    }
    finish(&tx, (&parent, staged.as_ref()), rebind)
}

fn terminal(state: &State) -> bool {
    // 已完成物理动作的记录可以缺少空隔离目录，未决事务缺目录不推断已释放。
    matches!(state, State::Aborted | State::Committed | State::Restored { .. })
}

fn restore_phase(tx: &mut Transaction<'_>, location: (&File, &Isolation<'_>)) -> io::Result<()> {
    // 准备阶段可能尚未来得及记新 ctime。以后阶段须精确匹配上次隔离时的实测印记。
    let seen = location.1.body()?;
    match (tx.record.state.clone(), seen) {
        (State::Prepared, Some(body)) if tx.record.target.stamp.after_rename(&body) => start_restore(tx, location, body),
        (State::Isolated { leaf }, Some(body)) if leaf == body => start_restore(tx, location, body),
        (State::Isolated { .. }, None) => {
            // 解除之后、事务结账之前退出时，只需要同步消失的叶名，不重建文件。
            location.1.sync()?;
            tx.advance(State::Committed)
        }
        (State::Prepared, None) => abort_before_move(tx, location),
        (State::Restoring { leaf }, _) => restore(tx, location, &leaf),
        _ => Err(invalid("隔离正文与持久日志不符，保留原名和隔离现场")),
    }
}

fn abort_before_move(tx: &mut Transaction<'_>, (parent, staged): (&File, &Isolation<'_>)) -> io::Result<()> {
    // 空隔离和仍在原名的完整旧印记共同证明没有移动，任一证据丢失都要保留现场。
    let path = tx.record.target.path();
    let original = leaf_mark(parent, leaf(&path)?)?;
    if original.as_ref() != Some(&tx.record.target.stamp) {
        return Err(invalid("尚未登记已隔离，但原名或其文件身份已变化"));
    }
    staged.sync()?;
    tx.advance(State::Aborted)
}

fn start_restore(tx: &mut Transaction<'_>, location: (&File, &Isolation<'_>), moved: FileMark) -> io::Result<()> {
    // 先保存已核验的隔离印记。重启观察到正文已离开隔离时，用此记录核对还原结果。
    tx.advance(State::Restoring { leaf: moved.clone() })?;
    restore(tx, location, &moved)
}

fn restore(tx: &mut Transaction<'_>, (parent, staged): (&File, &Isolation<'_>), moved: &FileMark) -> io::Result<()> {
    let path = tx.record.target.path();
    let name = leaf(&path)?;
    // 重启看到槽空时只验证原名，不重复操作。占名时由内核无覆盖拒绝。
    if let Some(body) = staged.body()? {
        if body != *moved {
            return Err(invalid("准备还原的隔离物已经变化"));
        }
        tx.record.target.open_parent()?;
        staged.restore(name).map_err(restore_error)?;
    }
    let returned = leaf_mark(parent, name)?.ok_or_else(|| invalid("无法复核已经还原的原文件"))?;
    if !moved.after_rename(&returned) {
        return Err(invalid("原名没有匹配已经还原的文件"));
    }
    // 软重启可能看到已改名但还未同步的条目，更新归还结果前补两端目录同步。
    staged.sync()?;
    tx.advance(State::Restored { leaf: returned })
}

fn restore_error(error: io::Error) -> io::Error {
    // 保留冲突类别和恢复状态；其他系统错误保留原 errno 供调用者归类。
    if error.kind() == io::ErrorKind::AlreadyExists {
        return io::Error::other("原名已被占用，现文件和原隔离物均已保留");
    }
    error
}

fn finish(tx: &Transaction<'_>, (parent, staged): (&File, Option<&Isolation<'_>>), rebind: bool) -> io::Result<Outcome> {
    let result = match &tx.record.state {
        State::Restored { leaf } => restored(&tx.record, leaf, rebind)?,
        State::Committed => Outcome::Completed,
        State::Aborted => Outcome::Aborted,
        _ => return Err(invalid("缓存隔离事项尚未结清")),
    };
    // 某些业务凭据必须在原锁释放后补绑。此前隔离为空，日志仍是唯一可信关联。
    if !matches!(result, Outcome::Waiting) {
        tx.finish(parent, staged)?;
    }
    Ok(result)
}

fn restored(record: &Record, returned: &FileMark, rebind: bool) -> io::Result<Outcome> {
    let target = &record.target;
    if target.authority.source != "resource_updater" {
        // 下载、组件和游戏的持久授权不含候选 ctime，下次扫描照常重验业务证明。
        return Ok(Outcome::Restored);
    }
    if !rebind {
        return Ok(Outcome::Waiting);
    }
    // 资源原凭据包含 ctime。经过正常改名后，必须再走其业务锁和原摘要才能更新。
    let root = target.root();
    let data = root.parent().ok_or_else(|| invalid("资源恢复记录无活动父目录"))?;
    let mut found = Inventory::default();
    // 用原活动数据根定位业务库，配置切换或数据库不可读时保持已归还的文件与登记。
    found.open_catalog(data);
    resource_updater::cache_restore_candidate((&root, &target.path()), (&target.authority.key, &target.stamp, returned), &mut found)?;
    Ok(Outcome::Restored)
}
