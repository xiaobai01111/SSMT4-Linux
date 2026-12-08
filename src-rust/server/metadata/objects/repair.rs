//! 只有已登记对象能修；同名损坏原件用交换保全，索引在文件同步与回读之后结算。
use super::super::scan::{save, state};
use super::{FileMark, Identity, ObjectDirectory, Store, descriptor, hash, indexed, invalid, leaf, registered, sql, stage_expected, valid};
use rusqlite::{TransactionBehavior, params};
use rustix::fs::{RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use std::{fs::File, io, time::SystemTime};
use uuid::Uuid;

// 设备号沿用已认证恢复卷的登记号；出生时间阻止重新使用 inode 的同名替换。
#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Content {
    identity: Identity,
    born: SystemTime,
    sha256: String,
}

impl Content {
    fn read(dir: &ObjectDirectory, name: &str) -> io::Result<Option<Self>> {
        let mut file = match leaf(dir, name) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        // 摘要读取可能跨越一次改名；比较同一目录下的名字而不是再次读取旧 FD。
        let before = FileMark::capture(&file)?;
        let content = Self { identity: dir.identity(&file)?, born: file.metadata()?.created()?, sha256: hash(&mut file)? };
        if FileMark::capture(&leaf(dir, name)?)? != before {
            return Err(invalid("恢复副本在检查期间发生变化"));
        }
        Ok(Some(content))
    }
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Prepared {
    token: Uuid,
    old: Option<Content>,
    new: Content,
}

impl Prepared {
    // 同一个名字在交换前是已同步的候选，交换后是原损坏 inode；后者不进入正常回收范围。
    fn filename(&self, id: &str) -> String {
        format!(".game-evidence-{id}-{}.original", self.token.simple())
    }

    // 恢复时只接受交换前后的两种完整组合，名字上的其他对象一律不接管。
    fn published(&self, store: &Store, id: &str, live: Option<&Content>) -> io::Result<bool> {
        let other = Content::read(&store.objects, &self.filename(id))?;
        if live == Some(&self.new) && other.as_ref() == self.old.as_ref() {
            Ok(true)
        } else if live == self.old.as_ref() && other.as_ref() == Some(&self.new) {
            Ok(false)
        } else {
            Err(invalid(format!("恢复对象 {id} 的暂存或原件身份已变化")))
        }
    }

    fn verify(&self, id: &str, indexed: Identity) -> io::Result<()> {
        if self.old.as_ref().is_some_and(|old| old.identity != indexed || old.sha256 == id) || self.new.sha256 != id {
            return Err(invalid("恢复副本暂存记录无法核对"));
        }
        Ok(())
    }

    fn publish(&self, store: &Store, (id, published): (&str, bool)) -> io::Result<()> {
        let dir = &store.objects;
        // 已交换的断点只做同步和回读，不能重新交换并把坏原件放回正式名字。
        if !published {
            let live = Content::read(dir, id)?;
            if self.published(store, id, live.as_ref())? {
                return Err(invalid("恢复副本暂存状态在发布前发生变化"));
            }
            // 已损坏的原件用交换保全；缺失时仍不能抢占期间出现的同名对象。
            let flags = if self.old.is_some() { RenameFlags::EXCHANGE } else { RenameFlags::NOREPLACE };
            renameat_with(&**dir, self.filename(id), &**dir, id, flags)?;
        }
        dir.sync_all()?;
        let live = Content::read(dir, id)?;
        if !self.published(store, id, live.as_ref())? {
            return Err(invalid("发布的恢复副本未通过回读"));
        }
        Ok(())
    }

    fn settle(&self, store: &mut Store, (id, indexed): (&str, Identity)) -> io::Result<()> {
        // 原索引仍属于已检查的对象才可结算，新索引与清除意图在同一事务提交。
        let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        let bindings = params![self.new.identity.0, self.new.identity.1, id, indexed.0, indexed.1];
        let changed = tx.execute("UPDATE objects SET dev=?1,ino=?2 WHERE digest=?3 AND dev=?4 AND ino=?5", bindings).map_err(sql)?;
        if changed != 1 {
            return Err(invalid("恢复副本索引所有权已变化"));
        }
        let _removed = tx.execute("DELETE FROM state WHERE name=?", [journal(id)]).map_err(sql)?;
        // 意图清除后仍须按正式读路径检查新登记。
        let committed = tx.commit().map_err(sql);
        committed?;
        registered(&store.db, &store.objects, id).map(drop)
    }
}

#[derive(Eq, PartialEq, Serialize)]
pub(in crate::server::metadata) struct Fault {
    indexed: Identity,
    original: Option<Content>,
    pending: Option<(Prepared, bool)>,
}

// 每个损坏摘要有独立断点；同一计划中其它对象不会消费此记录。
fn journal(id: &str) -> String {
    format!("gameEvidenceRepair:{id}")
}

/// 原件失踪或原 inode 摘要错误才是可维修故障；替换物和未经登记的名字都不接管。
pub(in crate::server::metadata) fn inspect(store: &Store, id: &str) -> io::Result<Option<Fault>> {
    if !valid(id) {
        return Err(invalid("恢复内容摘要格式无效"));
    }
    let indexed = indexed(&store.db, id)?.ok_or_else(|| invalid("原件没有对象所有权登记"))?;
    let live = Content::read(&store.objects, id)?;
    if let Some(pending) = state::<Prepared>(&store.db, &journal(id))? {
        pending.verify(id, indexed)?;
        let published = pending.published(store, id, live.as_ref())?;
        return Ok(Some(Fault { indexed, original: live, pending: Some((pending, published)) }));
    }
    match &live {
        Some(content) if content.identity != indexed => Err(invalid("恢复对象被同名替换")),
        Some(content) if content.sha256 == id => Ok(None),
        _ => Ok(Some(Fault { indexed, original: live, pending: None })),
    }
}

fn prepare(store: &Store, (id, indexed, old): (&str, Identity, Option<Content>), reader: File) -> io::Result<Prepared> {
    let dir = &store.objects;
    let path = descriptor(dir);
    let temp = tempfile::NamedTempFile::new_in(&path)?;
    // 缺失对象的 inode 可能被重新分配，暂存与待结算的索引身份必须可区分。
    let temp = if dir.identity(temp.as_file())? == indexed { tempfile::NamedTempFile::new_in(&path)? } else { temp };
    let (temp, sha256) = stage_expected(temp, reader, id)?;
    let new = Content { identity: dir.identity(temp.as_file())?, born: temp.as_file().metadata()?.created()?, sha256 };
    let prepared = Prepared { token: Uuid::new_v4(), old, new };
    // 不覆盖已有暂存名；即使它未被索引接管，也可能保全了一次维修的原件。
    temp.persist_noclobber(path.join(prepared.filename(id))).map_err(|error| error.error)?;
    dir.sync_all()?;
    // 文件暂存先持久化；索引记录发布意图之后才可切换正式名字。
    save(&store.db, &journal(id), &prepared)?;
    Ok(prepared)
}

pub(in crate::server::metadata) fn publish(
    store: &mut Store,
    (id, fault, reader): (&str, Fault, File),
    started: &mut bool,
) -> io::Result<()> {
    // 在对象锁内按最新现场复核，旧报告不能授权交换另一份损坏副本。
    if inspect(store, id)?.as_ref() != Some(&fault) {
        return Err(invalid("所选恢复副本在确认后发生变化"));
    }
    let (prepared, published) = match fault.pending {
        Some(found) => found,
        None => (prepare(store, (id, fault.indexed, fault.original), reader)?, false),
    };
    // 到此已持久化发布意图，后续任一错误都必须保留可继续的断点。
    *started = true;
    prepared.publish(store, (id, published))?;
    prepared.settle(store, (id, fault.indexed))
}
