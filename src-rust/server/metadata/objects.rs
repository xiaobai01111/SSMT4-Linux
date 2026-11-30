//! 文件先流式落盘并校验，随后才准许事务引用；仅回收索引登记且仍是同一 inode 的对象。
use super::{
    fixed::{Store, leaf},
    invalid, sql,
};
use crate::server::filesystem::descriptor;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufReader, Read, Seek, Write},
    os::unix::fs::MetadataExt,
};

pub(super) fn digest(data: &[u8]) -> String {
    crate::checksum::hex(Sha256::digest(data))
}

// 摘要既是身份也是文件名，必须先验证再交给目录句柄下的文件操作。
fn valid(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn hash(mut input: impl Read) -> io::Result<String> {
    let mut sha = Sha256::new();
    crate::checksum::update(&mut input, &mut sha)?;
    Ok(crate::checksum::hex(sha.finalize()))
}

// 回读以实际字节为准，不能用索引中的摘要代替计算结果。
pub(super) fn verified(dir: &File, id: &str) -> io::Result<File> {
    // 拒绝任意路径、非规范大小写和截短摘要。
    if !valid(id) {
        return Err(invalid("恢复内容摘要格式无效"));
    }
    let mut f = leaf(dir, id)?;
    if hash(&mut f)? != id {
        return Err(invalid("恢复对象内容与已登记摘要不符"));
    }
    f.rewind()?;
    Ok(f)
}

type Identity = (i64, i64);

fn identity(f: &File) -> io::Result<Identity> {
    let m = f.metadata()?;
    Ok((m.dev() as i64, m.ino() as i64))
}

// 索引中的所有权是独立于内容摘要的见证，不能通过扫描目录重建。
fn indexed(db: &Connection, id: &str) -> io::Result<Option<Identity>> {
    db.query_row("SELECT dev,ino FROM objects WHERE digest=?", [id], decode_identity).optional().map_err(sql)
}

fn decode_identity(row: &rusqlite::Row<'_>) -> rusqlite::Result<Identity> {
    let dev = row.get(0)?;
    let ino = row.get(1)?;
    Ok((dev, ino))
}

// SHA 相同也不接管同名替换；GC 和保存都以原来登记的 inode 认领对象。
fn verify_owned(dir: &File, id: &str, expected: Identity) -> io::Result<()> {
    let f = verified(dir, id)?;
    if identity(&f)? != expected {
        return Err(invalid("恢复对象被同名替换"));
    }
    Ok(())
}

fn record(db: &Connection, dir: &File, id: &str) -> io::Result<()> {
    let (dev, ino) = identity(&verified(dir, id)?)?;
    // 在无覆盖发布并同步目录后登记，引用不能领先于实际文件。
    let inserted = db.execute("INSERT INTO objects VALUES(?,?,?)", params![id, dev, ino]);
    inserted.map(drop).map_err(sql)
}

/// 核对已登记原件时，在命名/登记前拒绝不匹配的字节。
pub(super) fn stream_expected(db: &Connection, dir: &File, (mut reader, expected): (impl Read, &str)) -> io::Result<String> {
    let mut tmp = tempfile::NamedTempFile::new_in(descriptor(dir))?;
    // 同卷暂存；原件按字节流处理，大文件不进入 JSON 或内存缓冲区。
    io::copy(&mut reader, &mut tmp)?;
    tmp.as_file().sync_all()?;
    // 重新读暂存内容比仅计算输入流更严格，磁盘上的原件才是恢复来源。
    tmp.rewind()?;
    let id = hash(&mut tmp)?;
    if expected != id {
        return Err(invalid("原件不匹配已登记摘要"));
    }
    if let Some(identity) = indexed(db, &id)? {
        verify_owned(dir, &id, identity)?;
    } else {
        install(db, dir, (tmp, &id))?;
    }
    Ok(id)
}

// 调用者已核对所有权；未登记但同名的文件绝不覆盖或加入索引。
fn install(db: &Connection, dir: &File, (tmp, id): (tempfile::NamedTempFile, &str)) -> io::Result<()> {
    let published = tmp.persist_noclobber(descriptor(dir).join(id));
    published.map_err(publish_error)?;
    dir.sync_all()?;
    record(db, dir, id)
}

// 无登记的名字可能是用户文件或中断后留下的原件；两者都不在此处接管。

fn publish_error(error: tempfile::PersistError) -> io::Error {
    if error.error.kind() == io::ErrorKind::AlreadyExists {
        return invalid("同名恢复对象无登记，未接管现有文件");
    }
    error.error
}

/// 只有精确的单字段对象才是原件引用；普通用户字段不用于定位文件。
pub(super) fn references<'a>(v: &'a Value, out: &mut Vec<&'a str>) -> io::Result<()> {
    match v {
        Value::Array(values) => values.iter().try_for_each(|v| references(v, out)),
        Value::Object(fields) => object_references(fields, out),
        _ => Ok(()),
    }
}

fn object_references<'a>(fields: &'a serde_json::Map<String, Value>, out: &mut Vec<&'a str>) -> io::Result<()> {
    if fields.len() == 1
        && let Some(id) = fields.get("objectSha256")
    {
        let id = id.as_str().filter(|s| valid(s)).ok_or_else(|| invalid("原件引用无效"))?;
        out.push(id);
        return Ok(());
    }
    fields.values().try_for_each(|v| references(v, out))
}

/// 准备阶段先校验整组的版本和原件，再允许发布任一个小对象。
pub(super) struct Document<'a> {
    bytes: Vec<u8>,
    // 子件以借用的摘要保存，不把大对象本体加载到内存。
    children: Vec<&'a str>,
}

impl<'a> Document<'a> {
    pub fn validate(db: &Connection, dir: &File, value: &'a Value) -> io::Result<Self> {
        check_version(value)?;
        let mut children = Vec::new();
        references(value, &mut children)?;
        // 只要有一个子件损坏，就不能把小对象作为完整的恢复依据。
        for &id in &children {
            let identity = indexed(db, id)?.ok_or_else(|| invalid("原件没有对象所有权登记"))?;
            verify_owned(dir, id, identity)?;
        }
        Ok(Self { bytes: serde_json::to_vec(value)?, children })
    }

    /// 非覆盖发布和所有权登记后，同一索引事务才准许建立引用。
    pub fn publish(self, db: &Connection, dir: &File) -> io::Result<String> {
        let id = digest(&self.bytes);
        if let Some(identity) = indexed(db, &id)? {
            verify_owned(dir, &id, identity)?;
        } else {
            let mut tmp = tempfile::NamedTempFile::new_in(descriptor(dir))?;
            tmp.write_all(&self.bytes)?;
            tmp.as_file().sync_all()?;
            install(db, dir, (tmp, &id))?;
        }
        // 即使正文已存在，也由本事务确认所有引用边；重复发布不产生额外边。
        for child in self.children {
            add_link(db, (&id, child))?;
        }
        Ok(id)
    }
}

fn add_link(db: &Connection, (parent, child): (&str, &str)) -> io::Result<()> {
    let inserted = db.execute("INSERT OR IGNORE INTO links VALUES(?,?)", params![parent, child]);
    inserted.map(drop).map_err(sql)
}

pub(super) fn store_document(db: &Connection, dir: &File, v: &Value) -> io::Result<String> {
    let document = Document::validate(db, dir, v)?;
    document.publish(db, dir)
}

fn check_version(v: &Value) -> io::Result<()> {
    if v["formatVersion"].as_u64() != Some(1) {
        return Err(invalid("恢复格式版本不受支持"));
    }
    Ok(())
}

// 读取端也检查协议版本；字节匹配并不意味着当前版本能够解释正文。
pub(super) fn value(dir: &File, id: &str) -> io::Result<Value> {
    let v: Value = serde_json::from_reader(BufReader::new(verified(dir, id)?))?;
    check_version(&v)?;
    Ok(v)
}

// 除内容外还核对 SQLite 自身的结构与引用；读不到索引不是空库。
fn check_index(db: &Connection) -> io::Result<()> {
    let result: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0)).map_err(sql)?;
    let foreign_keys = "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)";
    let fk: bool = db.query_row(foreign_keys, [], |row| row.get(0)).map_err(sql)?;
    if result != "ok" || fk {
        return Err(invalid("恢复索引一致性校验失败"));
    }
    Ok(())
}

pub(super) fn check(store: &Store) -> io::Result<()> {
    check_index(&store.db)?;
    let mut stmt = store.db.prepare("SELECT dev,ino,digest FROM objects").map_err(sql)?;
    let mut rows = stmt.query([]).map_err(sql)?;
    // 逐行读取，SQLite 持有读事务期间，GC 不能先提交这些对象的引用删除。
    while let Some(row) = rows.next().map_err(sql)? {
        let id: String = row.get(2).map_err(sql)?;
        let identity = decode_identity(row).map_err(sql)?;
        verify_owned(&store.objects, &id, identity)?;
    }
    Ok(())
}

/// 只沿本次释放的引用回收；新写入、尚未关联的流式原件不因另一个事务提交而消失。
pub(super) fn release(store: &mut Store, id: &str) -> io::Result<()> {
    let tx = store.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(sql)?;
    let unused = tx
        .query_row(
            "SELECT dev,ino FROM objects WHERE digest=?1
         AND NOT EXISTS(SELECT 1 FROM pinned WHERE digest=?1)",
            [id],
            decode_identity,
        )
        .optional()
        .map_err(sql)?;
    // 被现行、上一代、待办或历史钉住的对象在 pinned 中都有记录。
    let Some((dev, ino)) = unused else {
        return Ok(());
    };
    let children = child_ids(&tx, id)?;
    verify_owned(&store.objects, id, (dev, ino))?;
    let deleted = tx.execute("DELETE FROM objects WHERE digest=?", [id]);
    deleted.map_err(sql)?;
    // 删除索引先提交。崩溃只会留下无引用字节；不能编造一条指向已删文件的记录。
    let committed = tx.commit().map_err(sql);
    committed?;
    // 对象目录锁跨过提交与 unlink；所有发布也持该锁，避免另一写者重新引用同名内容。
    let removed = fs::remove_file(descriptor(&store.objects).join(id));
    removed?;
    store.objects.sync_all()?;
    for child in children {
        release(store, &child)?;
    }
    Ok(())
}

// 从旧引用出发，保留独立业务对象仍在引用的子原件。
fn child_ids(db: &Connection, id: &str) -> io::Result<Vec<String>> {
    let mut stmt = db.prepare("SELECT child FROM links WHERE parent=?").map_err(sql)?;
    let rows = stmt.query_map([id], |r| r.get(0)).map_err(sql)?;
    rows.collect::<rusqlite::Result<_>>().map_err(sql)
}
