//! 只在返回独占维护的进程中从暂存档案发布。索引日志先落地，活动目录换名之后再核对并结算。
use super::{
    Manifest, PROFILE_PLAN, ProfilePlan, ProfilePreview, RESET_EVIDENCE, ReceiptItem, Targets,
    directory::{Original, Pinned, Root, TOKEN, sync_tree},
    save_held, stage_targets, stale,
};
use crate::server::{
    filesystem::{descriptor, write_new_at},
    metadata::{
        browser::{RECOVERY_ORIGIN, identity::PROFILE_DIR, offline},
        fixed::{Store, leaf},
        invalid,
        rebuild_receipt::Domain,
        scan::{save, state},
        sql,
        witness::ObjectDirectory,
    },
};
use rusqlite::{Connection, TransactionBehavior, params};
use rustix::fs::{Mode, RenameFlags, mkdirat, renameat_with};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

// 暂存日志标记恢复入口，随机凭据标记新档案，两者一同核对不能互相替代。
const STAGE: &str = "browserProfileStage";
const PUBLISHING: &str = "publishing";
const COMPENSATION: &str = "browserProfileCompensation";
// 补偿记录按数据根绑定故障，不能给其他卷的同名档案套用同一结论。
const COMPENSATION_CODE: &str = "METADATA_BROWSER_PROFILE_COMPENSATION";
pub(super) const COMPENSATION_BLOCKER: &str = "dataRecovery.reason.browserProfileCompensation";

pub(in crate::server::metadata) fn compensation_root(db: &Connection) -> io::Result<Option<String>> {
    state(db, COMPENSATION)
}

pub(in crate::server::metadata) fn compensation_issue() -> io::Error {
    io::Error::other(crate::UiIssue::new(
        COMPENSATION_CODE,
        "无法确认 Chromium 原档案已安全退回原位置，已暂停档案写入。请退出启动器，把原数据卷上的保全目录 .browser-profile-original-*、对应的暂存目录 .browser-profile-* 以及仍存在的 electron 目录复制到其他存储，并联系支持人工恢复。请勿移动、覆盖或删除这些目录；重启不会继续发布。",
    ))
}

pub(super) fn is_compensation_issue(error: &io::Error) -> bool {
    crate::UiIssue::from_io(error).is_some_and(|issue| issue.code == COMPENSATION_CODE)
}

// 补偿结果未知时禁止正常续作，即使仍能读到完好的暂存日志。
fn resumable(db: &Connection) -> io::Result<Option<Journal>> {
    if compensation_root(db)?.is_some() {
        return Err(compensation_issue());
    }
    state(db, STAGE)
}

pub(super) fn staged(db: &Connection) -> io::Result<bool> {
    resumable(db).map(|journal| journal.is_some())
}

// 日志不存绝对路径，随机名与不变身份足以定位两种持久状态。
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Journal {
    id: Uuid,
    identity: String,
}

// 原档案若存在则先改名至保全位置，暂存和活动档案由独立凭据识别。
enum Location {
    Staged(Pinned),
    Installed(Pinned),
}

// 名字由结构化 UUID 推导，不能把损坏日志解释成路径。
fn stage_name(id: Uuid) -> String {
    format!(".browser-profile-{id}")
}

fn archive_name(id: Uuid) -> String {
    format!(".browser-profile-original-{id}")
}

impl Journal {
    fn locate(&self, root: &Root, original: Option<&Original>) -> io::Result<Location> {
        let stage = self.staged(root)?;
        let active = root.private_profile(PROFILE_DIR)?;
        let archive = root.original(&archive_name(self.id))?;
        if let Some(staged) = stage {
            let current = active.as_ref().map(Pinned::original).transpose()?;
            if (archive.is_none() && current.as_ref() == original)
                || (current.is_none() && archive.is_some() && archive.as_ref() == original)
            {
                return Ok(Location::Staged(staged));
            }
        } else if let Some(active) = active
            && archive.as_ref() == original
            && self.matches(&active)?
            && root.private_profile(&stage_name(self.id))?.is_none()
        {
            return Ok(Location::Installed(active));
        }
        Err(invalid("Chromium 暂存、保全或活动目录的身份不符，保留现有目录"))
    }

    fn matches(&self, profile: &Pinned) -> io::Result<bool> {
        if profile.identity != self.identity {
            return Ok(false);
        }
        // 正常换名保持随机凭据；仅 inode 号码相同不能认领中断后新建的空档案。
        let mut token = match leaf(&profile.directory, TOKEN) {
            Ok(token) => token,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        // 不解析宽松文本或前缀，文件必须恰好包含当前日志的二进制 UUID。
        let mut bytes = [0; 16];
        if token.metadata()?.len() != bytes.len() as u64 {
            return Ok(false);
        }
        token.read_exact(&mut bytes)?;
        Ok(self.id.as_bytes() == &bytes)
    }

    // 这里只复查原暂存名，不检查或打开失败后可能被别的进程占用的活动路径。
    fn staged(&self, root: &Root) -> io::Result<Option<Pinned>> {
        match root.private_profile(&stage_name(self.id))? {
            Some(profile) if self.matches(&profile)? => Ok(Some(profile)),
            _ => Ok(None),
        }
    }

    fn publish(&self, root: &Root, original: Option<&Original>, retry: Option<&Targets>) -> io::Result<Pinned> {
        root.attached()?;
        if let Location::Staged(staged) = self.locate(root, original)? {
            self.rename_stage(root, &staged, (original, retry))?;
        }
        // 文件和暂存目录此前已同步；另同步父目录以持久化换名，再发成功回执。
        root.directory.sync_all()?;
        match self.locate(root, original)? {
            Location::Installed(profile) => Ok(profile),
            Location::Staged(_) => Err(stale()),
        }
    }

    fn rename_stage(&self, root: &Root, staged: &Pinned, (original, retry): (Option<&Original>, Option<&Targets>)) -> io::Result<()> {
        if let Some(targets) = retry {
            // 中断时间内暂存可遭调换；回读和同步后，改名前再核对名字。
            staged.verify(targets, false)?;
            sync_tree(&staged.directory)?;
        }
        root.attached()?;
        self.require_staged(root, original)?;
        if let Some(original) = original {
            self.archive_original(root, original)?;
        }
        let name = stage_name(self.id);
        let moved = renameat_with(&root.directory, name.as_str(), &root.directory, PROFILE_DIR, RenameFlags::NOREPLACE);
        moved.map_err(Into::into)
    }

    fn archive_original(&self, root: &Root, original: &Original) -> io::Result<()> {
        let archive = archive_name(self.id);
        if root.original(&archive)?.as_ref() == Some(original) {
            return Ok(());
        }
        renameat_with(&root.directory, PROFILE_DIR, &root.directory, archive.as_str(), RenameFlags::NOREPLACE)?;
        // 防止检查后的并发替换被认作原件。恢复名字也只用不覆盖的改名。
        let verified = root.original(&archive);
        if !matches!(&verified, Ok(Some(archived)) if archived == original) {
            renameat_with(&root.directory, archive.as_str(), &root.directory, PROFILE_DIR, RenameFlags::NOREPLACE)?;
            return Err(stale());
        }
        root.directory.sync_all()
    }

    fn require_staged(&self, root: &Root, original: Option<&Original>) -> io::Result<()> {
        match self.locate(root, original)? {
            Location::Staged(_) => Ok(()),
            Location::Installed(_) => Err(stale()),
        }
    }

    // 完成私有工作树并落盘后才允许写发布日志，工作进程不触碰旧位置。
    fn fill(&self, root: &Root, staged: &Pinned, (original, targets): (Option<&Original>, &Targets)) -> io::Result<()> {
        write_new_at(&staged.directory, TOKEN.as_ref(), |file| file.write_all(self.id.as_bytes()))?;
        stage_targets(&staged.profile()?, targets)?;
        staged.verify(targets, false)?;
        self.require_staged(root, original)?;
        sync_tree(&staged.directory)?;
        root.directory.sync_all()
    }
}

// 每次提交都比对原绑定和确认指纹；整个阶段不授权替换任何其他客户端计划。
pub(super) struct Confirmed<'a> {
    root: &'a Root,
    old: &'a str,
    plan: &'a ProfilePlan,
}

impl<'a> Confirmed<'a> {
    pub(super) fn new(root: &'a Root, old: &'a str, plan: &'a ProfilePlan) -> Self {
        Self { root, old, plan }
    }

    pub(super) fn apply(
        &self,
        store: &mut Store,
        (targets, preview): (&Targets, &ProfilePreview),
        held: Vec<(String, String, i64)>,
    ) -> io::Result<()> {
        let saved = resumable(&store.db)?;
        self.queue(&store.db, saved.as_ref())?;
        let retry = saved.is_some().then_some(targets);
        // 首发使用刚通过校验的暂存；续作才重新打开私有档案核对后态。
        let journal = self.stage_or_resume(store, targets, saved)?;
        let published = journal.publish(self.root, self.plan.original.as_ref(), retry);
        let installed =
            published.map_err(|error| cleanup_failure(error, self.abandon_unpublished(&mut store.db, &journal, return_original)))?;
        // 活动档案由独立进程读回，失败保留原绑定和发布日志供下次核对。
        installed.verify(targets, true)?;
        let receipt = preview.receipt_after_readback(&self.plan.items)?;
        self.finish(store, (&journal, &installed), (held, receipt))?;
        offline::keep_profile(&installed.identity);
        Ok(())
    }

    fn stage_or_resume(&self, store: &mut Store, targets: &Targets, saved: Option<Journal>) -> io::Result<Journal> {
        if let Some(journal) = saved {
            return Ok(journal);
        }
        let journal = stage_profile(self.root, self.plan.original.as_ref(), targets)?;
        // 一旦尝试写日志就不再清理；提交失败也可能留下待检查的持久记录。
        self.record(store, &journal)?;
        Ok(journal)
    }

    // 无论首发还是续作，必须仍持有对应待办；不能借普通发布中的全局状态越权。
    fn queue(&self, db: &Connection, journal: Option<&Journal>) -> io::Result<()> {
        let pending = state::<ProfilePlan>(db, PROFILE_PLAN)?;
        let publishing = state::<bool>(db, PUBLISHING)?.unwrap_or(false);
        let saved = state::<Journal>(db, STAGE)?;
        let native = db.query_row("SELECT EXISTS(SELECT 1 FROM steps)", [], |r| r.get::<_, bool>(0)).map_err(sql)?;
        // 不推进待办；这一检查既用于写阶段，也用于判断能否安全解锁取消。
        if pending.as_ref() != Some(self.plan) || publishing != journal.is_some() || saved.as_ref() != journal || native {
            return Err(stale());
        }
        Ok(())
    }

    // 只有头的世代和摘要随索引复核，不在持 SQLite 写锁时读取大对象。
    fn witness(&self, (db, objects): (&Connection, &ObjectDirectory), journal: Option<&Journal>) -> io::Result<()> {
        self.queue(db, journal)?;
        self.root.attached()?;
        if self.root.binding(db, objects)?.as_deref() != Some(self.old)
            || Manifest::load(db)?.fingerprint(self.root, self.old)? != self.plan.manifest
        {
            return Err(stale());
        }
        Ok(())
    }

    // 待办、目录和基线仍须在同一次写事务中重验，避免记录已经失效的暂存。
    fn record(&self, store: &mut Store, journal: &Journal) -> io::Result<()> {
        let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        self.witness((&tx, &store.objects), None)?;
        journal.require_staged(self.root, self.plan.original.as_ref())?;
        // 日志和不可取消标记必须原子先于改名；中断后只续同一个 inode。
        save(&tx, STAGE, journal)?;
        save(&tx, PUBLISHING, true)?;
        let committed = tx.commit();
        committed.map_err(sql)
    }

    // 这段事务发生在发布位置独立回读之后，旧绑定始终是唯一允许替换的原件。
    fn finish(
        &self,
        store: &mut Store,
        (journal, profile): (&Journal, &Pinned),
        (held, receipt): (Vec<(String, String, i64)>, Vec<ReceiptItem>),
    ) -> io::Result<()> {
        let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        self.witness((&tx, &store.objects), Some(journal))?;
        if !matches!(journal.locate(self.root, self.plan.original.as_ref())?, Location::Installed(_)) {
            return Err(stale());
        }
        let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        let time = u64::try_from(elapsed.as_millis()).map_err(io::Error::other)?;
        // 成功回读只换绑定与结算状态；不推进任何可信头或处理其他业务的数据。
        save(&tx, &self.root.key, &profile.identity)?;
        save_held(&tx, &profile.identity, &held)?;
        Domain::Browser.settle(&tx, time, Some(receipt))?;
        let cleared = tx.execute(
            "DELETE FROM state WHERE name IN (?1,?2,?3,?4,?5,'planLayout')",
            params![PROFILE_PLAN, STAGE, PUBLISHING, RESET_EVIDENCE, RECOVERY_ORIGIN],
        );
        cleared.map_err(sql)?;
        crate::server::metadata::plan::clear_blocker(&tx)?;
        let committed = tx.commit();
        committed.map_err(sql)
    }

    // 不根据系统错误猜改名是否执行，由实际目录见证决定是否能退出不可逆阶段。
    fn abandon_unpublished(
        &self,
        db: &mut Connection,
        journal: &Journal,
        restore: impl FnOnce(&Root, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        self.queue(&tx, Some(journal))?;
        self.root.attached()?;
        // NOREPLACE 或暂存回读失败后，只有原 inode 仍在暂存名时才能恢复取消资格。
        let Some(staged) = journal.staged(self.root)? else { return Ok(()) };
        let archive = archive_name(journal.id);
        let put_back = self.needs_original_return(&archive);
        // 无法证明不需要回移时也先保护，再如实返回相应读错。
        let protecting = !matches!(&put_back, Ok(false));
        let tx = if protecting {
            // 先提交保护状态；回移、同步或其后的索引提交中断都不能自动转为向前续作。
            save(&tx, COMPENSATION, &self.root.key)?;
            let committed = tx.commit();
            committed.map_err(sql)?;
            db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?
        } else {
            tx
        };
        let complete = || -> io::Result<()> {
            if put_back? {
                self.restore_archived_original(&tx, (journal, &archive), restore)?;
            }
            // 只撤销已证明没发布的阶段；用户仍可选择重试或取消。
            let cleared = tx.execute("DELETE FROM state WHERE name IN (?1,?2,?3)", params![STAGE, PUBLISHING, COMPENSATION]);
            cleared.map_err(sql)?;
            let committed = tx.commit();
            committed.map_err(sql)
        };
        let cleared = complete();
        // 尚未提交清理时保留保护状态，错误仍带上实际失败的类型和原因。
        if protecting {
            cleared.map_err(|error| io::Error::new(error.kind(), format!("{}：{error}", compensation_issue())))?;
        } else {
            cleared?;
        }
        self.root.discard(&stage_name(journal.id), &staged)
    }

    fn needs_original_return(&self, archive: &str) -> io::Result<bool> {
        let original = self.plan.original.as_ref();
        match (original, self.root.original(archive)) {
            (_, Ok(None)) => Ok(false),
            (Some(original), Ok(Some(archived))) if &archived == original => Ok(true),
            // 保全名异常时仍可凭活动原件证明无须回移；不能接受其他同名目录。
            _ => {
                let active = self.root.original(PROFILE_DIR)?;
                (active.as_ref() == original).then_some(false).ok_or_else(stale)
            }
        }
    }

    fn restore_archived_original(
        &self,
        db: &Connection,
        (journal, archive): (&Journal, &str),
        restore: impl FnOnce(&Root, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        // 提交保护记录之后锁已释放过，回移前再次核对待办、卷和保全原件。
        self.queue(db, Some(journal))?;
        self.root.attached()?;
        if self.root.original(archive)?.as_ref() != self.plan.original.as_ref() {
            return Err(stale());
        }
        restore(self.root, archive)?;
        // 原名恢复落盘后才允许清除保护记录。
        self.root.directory.sync_all()
    }
}

fn return_original(root: &Root, archive: &str) -> io::Result<()> {
    renameat_with(&root.directory, archive, &root.directory, PROFILE_DIR, RenameFlags::NOREPLACE).map_err(Into::into)
}

fn stage_profile(root: &Root, original: Option<&Original>, targets: &Targets) -> io::Result<Journal> {
    root.attached()?;
    if root.original(PROFILE_DIR)?.as_ref() != original {
        return Err(stale());
    }
    let id = Uuid::new_v4();
    let name = stage_name(id);
    // mkdirat 不接受旧目录或同名替换，父目录句柄把暂存限制在活动卷上。
    mkdirat(&root.directory, name.as_str(), Mode::RWXU)?;
    // 极少数在打开前被换入的非空目录不可领用，也不进清理路径。
    let staged = root.private_profile(&name)?.ok_or_else(stale)?;
    if fs::read_dir(descriptor(&staged.directory))?.next().transpose()?.is_some() {
        return Err(stale());
    }
    let journal = Journal { id, identity: staged.identity.clone() };
    let verified = journal.fill(root, &staged, (original, targets));
    verified.map(|()| journal).map_err(|error| cleanup_failure(error, root.discard(&name, &staged)))
}

fn cleanup_failure(failure: io::Error, cleanup: io::Result<()>) -> io::Error {
    // 清理失败不遮蔽导致重建停止的原始故障，也不尝试删除其他名字。
    match cleanup {
        Ok(()) => failure,
        Err(error) => io::Error::new(failure.kind(), format!("{failure}；清理 Chromium 暂存失败：{error}")),
    }
}

#[cfg(test)]
mod tests;
