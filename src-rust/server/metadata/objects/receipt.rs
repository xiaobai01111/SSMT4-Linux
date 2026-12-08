//! 业务回执可以回滚；摘要文件无覆盖发布之前，先单独提交该暂存 inode 的所有权见证。
use super::{Document, Identity, ObjectDirectory, digest, hash, indexed, invalid, leaf, record, sql, verify_owned};
use crate::server::{filesystem::descriptor, metadata::scan};
use rusqlite::{Connection, Transaction, params};
use rustix::fs::{RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Write},
};

// 意图只授权约定前缀与长度的私有暂存名；不允许从索引取任意路径。
const PREFIX: &str = ".receipt-";
const RANDOM_BYTES: usize = 16;

// 意图持久化的是发布前的 inode，文件摘要相同也不能代替其所有权。
#[derive(Deserialize, Serialize)]
struct Intent {
    temp: String,
    identity: Identity,
}

// 只有确切的缺失才允许暂存；权限或文件类型错误仍须报告。
fn existing(dir: &ObjectDirectory, name: &str) -> io::Result<Option<File>> {
    match leaf(dir, name) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Intent {
    fn stage(db: &Connection, dir: &ObjectDirectory, (key, id, bytes): (&str, &str, &[u8])) -> io::Result<Self> {
        if existing(dir, id)?.is_some() {
            return Err(invalid("同名恢复对象无登记，未接管现有文件"));
        }
        let mut temp = tempfile::Builder::new().prefix(PREFIX).rand_bytes(RANDOM_BYTES).tempfile_in(descriptor(dir))?;
        temp.write_all(bytes)?;
        // 先同步字节再同步目录，避免索引持久化了尚不存在的暂存名字。
        temp.as_file().sync_all()?;
        dir.sync_all()?;
        let name = temp.path().file_name().and_then(|n| n.to_str()).ok_or_else(|| invalid("恢复暂存文件名无效"))?;
        let intent = Self { temp: name.to_owned(), identity: dir.identity(temp.as_file())? };
        let recorded = db.execute("INSERT INTO state(name,value) VALUES(?,?)", params![key, serde_json::to_string(&intent)?]);
        recorded.map_err(sql)?;
        // 从此名字属于已提交的意图；失败或进程退出均不能再由临时文件析构清理。
        temp.keep().map_err(|e| e.error)?;
        Ok(intent)
    }

    fn publish(&self, dir: &ObjectDirectory, id: &str) -> io::Result<()> {
        let valid_name =
            self.temp.strip_prefix(PREFIX).is_some_and(|s| s.len() == RANDOM_BYTES && s.bytes().all(|b| b.is_ascii_alphanumeric()));
        if !valid_name {
            return Err(invalid("恢复对象暂存见证无效"));
        }
        // 如果上次已完成改名，只能复用同一 inode，不能覆盖同名原件。
        if let Some(file) = existing(dir, id)? {
            if dir.identity(&file)? != self.identity {
                return Err(invalid("恢复对象被同名替换"));
            }
        } else {
            let staged = leaf(dir, &self.temp)?;
            if dir.identity(&staged)? != self.identity || hash(staged)? != id {
                return Err(invalid("恢复暂存对象不匹配已登记的来源"));
            }
            renameat_with(&**dir, self.temp.as_str(), &**dir, id, RenameFlags::NOREPLACE)?;
        }
        // 即使上次已改名，也可能中断在目录同步前；重试后才能交给回执事务。
        dir.sync_all()
    }
}

// 发布只准备可核验的字节；真正的索引所有权随业务回执一起提交。
pub(in crate::server::metadata) struct ReceiptObject<'a> {
    id: String,
    identity: Identity,
    intent: Option<String>,
    children: Vec<&'a str>,
}

impl<'a> Document<'a> {
    pub(in crate::server::metadata) fn stage_receipt(self, db: &mut Connection, dir: &ObjectDirectory) -> io::Result<ReceiptObject<'a>> {
        let id = digest(&self.bytes);
        let (identity, intent) = match indexed(db, &id)? {
            Some(identity) => (identity, None),
            None => {
                let key = format!("receipt-object-{id}");
                let intent = match scan::state::<Intent>(db, &key)? {
                    Some(intent) => intent,
                    None => Intent::stage(db, dir, (&key, &id, &self.bytes))?,
                };
                intent.publish(dir, &id)?;
                (intent.identity, Some(key))
            }
        };
        Ok(ReceiptObject { id, identity, intent, children: self.children })
    }
}

impl ReceiptObject<'_> {
    pub(in crate::server::metadata) fn register(self, tx: &Transaction<'_>, dir: &ObjectDirectory) -> io::Result<String> {
        verify_owned(dir, &self.id, self.identity)?;
        if let Some(key) = self.intent {
            // 同一批可含相同正文；首个成员完成登记，后续成员复用同一对象。
            if indexed(tx, &self.id)?.is_none() {
                record(tx, &self.id, self.identity)?;
            }
            // 登记与意图删除共享事务，失败时原意图仍可供接手方核对。
            tx.execute("DELETE FROM state WHERE name=?", [key]).map_err(sql)?;
        }
        Document::link(tx, self.id, self.children)
    }
}
