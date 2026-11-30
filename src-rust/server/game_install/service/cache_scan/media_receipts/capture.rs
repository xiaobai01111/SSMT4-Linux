//! 发布和旧版归档趁下载凭据仍完整逐件确权；只有整组取证成功才提交。

use super::{
    ReceiptSet, Record, invalid,
    leaf::{Leaf, Origin},
    settlement,
};
use crate::server::{
    download::{self, CacheTransfer, object_identity},
    game_install::{
        deploy::CacheDeployment,
        manifest::Install,
        transfer::{self, Frozen, parent_of},
    },
    task_cache,
};
use rusqlite::{Connection, Statement, params};
use std::{
    fs::File,
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

// 标记与逐件记录分离；直装介质已移走时也需要可供重启读取的空标记。
const SNAPSHOT_INSERT: &str = "INSERT INTO game_media_snapshots(job_id,task_identity,plan_sha256,
    integrity_sha256,ended_seconds,ended_nanos,wizard_lock) VALUES(?1,?2,?3,?4,?5,?6,?7)";
const RECEIPT_INSERT: &str = "INSERT INTO game_media_receipts(job_id,path,member_id,base_identity,
    parent_identity,device,inode,byte_length,modified_seconds,modified_nanos,setup_sha256)
    VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)";

// 发布者已排空子传输并同步正式收据；旧版调用者还须先持久化经核验的正式元数据。
// 自动提交连接由这里开启事务，任何兄弟取证失败都不能留下部分归档标记。
pub(in crate::server::game_install::service) fn snapshot(
    db: &Connection,
    root: &Path,
    (record, ended): (&Record, SystemTime),
) -> io::Result<()> {
    let previous = ReceiptSet::load(db, record)?;
    // 成功标志同样允许没有介质；已结任务重放不再打开任何过程文件。
    if previous.is_some() && record.phase == "complete" {
        return Ok(());
    }
    let (path, task) = task_cache::open_task(root, record.id)?;
    super::super::check_binding(&task, record, record.id)?;
    let deploy = CacheDeployment::load((root, &task), (record.id, record.sha()?))?;
    let integrity = deploy.as_ref().and_then(CacheDeployment::published_digest);
    check_publication(db, record, (deploy.as_ref(), integrity))?;
    // 断电可能发生在归档后、成功登记前。只接受同一发布基线，不重新确权。
    if let Some(previous) = previous {
        return (previous.integrity.as_deref() == integrity).then_some(()).ok_or_else(invalid);
    }
    let tx = db.unchecked_transaction().map_err(io::Error::other)?;
    save_marker(&tx, (&task, record), (ended, integrity))?;
    // 媒体标记先于正式登记提交，本事务成功不等于获得了释放资格。
    // 旧 V5 无独立基线，之前亦不能释放介质。可记空标志，但不能回填猜测的文件。
    if let Some(deploy) = deploy.as_ref().filter(|_| integrity.is_some()) {
        save_leaves(&tx, (root, &path, &task), (record, deploy))?;
    }
    let committed = tx.commit();
    committed.map_err(|error| io::Error::other(format!("提交介质归属：{error}")))
}

fn check_publication(db: &Connection, record: &Record, (deploy, integrity): (Option<&CacheDeployment>, Option<&str>)) -> io::Result<()> {
    // 预写尚未产生成功历史，真实发布回执与完成准备阶段是前置条件。
    let ready = match record.phase.as_str() {
        "publishing" => deploy.is_some_and(CacheDeployment::has_publication_receipt),
        "complete" => settlement::complete(db, record, integrity)?,
        _ => false,
    };
    ready.then_some(()).ok_or_else(invalid)
}

fn save_marker(db: &Connection, (task, record): (&File, &Record), (ended, integrity): (SystemTime, Option<&str>)) -> io::Result<()> {
    // 向导锁是长久保留的实际文件，不随过程日志回收。
    let wizard = wizard_identity(task, record.attempt.is_some() && integrity.is_some())?;
    let (seconds, nanos) = clock_parts(ended)?;
    // SQLite 只存最终可复核的信息，不持久保存分卷的请求或重试详情。
    let inserted = db.execute(
        SNAPSHOT_INSERT,
        params![record.id, &record.directory[..], record.sha()?, integrity, seconds, nanos, wizard.as_ref().map(<[_; 16]>::as_slice),],
    );
    inserted.map(drop).map_err(io::Error::other)
}

fn wizard_identity(task: &File, required: bool) -> io::Result<Option<[u8; 16]>> {
    if !required {
        return Ok(None);
    }
    let file = task_cache::open_record(task, "installer.lock".as_ref())?.ok_or_else(invalid)?;
    Ok(Some(object_identity(&file)?))
}

fn clock_parts(ended: SystemTime) -> io::Result<(i64, i64)> {
    // 保持完整纳秒精度，升级动作不得把原有保留起点移动到现在。
    let (elapsed, sign) = match ended.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => (elapsed, 1),
        Err(before) => (before.duration(), -1),
    };
    let seconds = i64::try_from(elapsed.as_secs()).map_err(io::Error::other)? * sign;
    let nanos = i64::from(elapsed.subsec_nanos()) * sign;
    Ok((seconds, nanos))
}

fn save_leaves(
    db: &Connection,
    (root, path, task): (&Path, &Path, &File),
    (record, deploy): (&Record, &CacheDeployment),
) -> io::Result<()> {
    // 直装将原媒体移入正式根，且没有展开向导；下载正文不再属于缓存。
    let media = deploy.media(task)?;
    if media.is_none() && record.attempt.is_none() {
        return Ok(());
    }
    let (frozen, _) = super::super::frozen(root, (task, record), db)?;
    let scope = MemberScope { frozen: &frozen, task, path, media: media.as_ref() };
    let mut insert = db.prepare(RECEIPT_INSERT).map_err(io::Error::other)?;
    download::cache_game_members(&frozen, (path, task), |index, member| scope.save(&mut insert, (index, &member)))?;
    save_setup(&mut insert, (task, record), (deploy, &frozen))
}

// 保存时保留同批冻结计划和目标根；传输层不会提供允许直接持久化的相对路径。
struct MemberScope<'a> {
    frozen: &'a Frozen,
    task: &'a File,
    path: &'a Path,
    // 介质根可以不存在，但仍要确认这批向导的兄弟传输早已排空。
    media: Option<&'a File>,
}

impl MemberScope<'_> {
    fn save(&self, insert: &mut Statement<'_>, (index, member): (usize, &CacheTransfer)) -> io::Result<()> {
        // 任一兄弟仍有旧暂存或恢复意图时，整组快照不能提交。
        if member.holds_target() {
            return Err(invalid());
        }
        member.logs(|_, _| Ok(()))?;
        let Some(media) = self.media else {
            return Ok(());
        };
        let parent = parent_of(media, &self.frozen.plan().assets[index].path, false)?;
        let member_id = self.frozen.id_at(index)?.0;
        member.payloads(&parent, |absolute, file| {
            // 下载层回传目标绝对名，持久证明不得携带活动数据盘的布局。
            let relative = absolute.strip_prefix(self.path).map_err(|_| invalid())?;
            Leaf::save(insert, (self.task, self.frozen.parent()), (relative, file, Origin::Member(member_id)))
        })
    }
}

fn save_setup(
    insert: &mut Statement<'_>,
    (task, record): (&File, &Record),
    (deploy, frozen): (&CacheDeployment, &Frozen),
) -> io::Result<()> {
    if !matches!(&frozen.plan().install, Install::Archive { setup: Some(_), .. }) {
        return Ok(());
    }
    // 先读旧摘要，随后由 unpacked_setup 验证原正文与旧布局；不重新散列同一正文。
    #[derive(serde::Deserialize)]
    struct Setup {
        digest: String,
    }
    let saved = task_cache::load::<Setup>(task, "installer-media.json".as_ref())?;
    // 旧任务可能已经清理过 setup，缺失不能由同目录的其他叶补位。
    let setup = deploy.unpacked_setup(task, (record.id, record.sha()?, frozen.plan()))?;
    let Some((path, file)) = setup else {
        return Ok(());
    };
    let digest = transfer::decode::<32>(&saved.ok_or_else(invalid)?.digest)?;
    Leaf::save(insert, (task, record.id), (&path, &file, Origin::Setup(&digest)))
}
