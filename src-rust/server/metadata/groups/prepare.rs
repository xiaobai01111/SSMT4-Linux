//! 在对象目录锁内核对完整候选组，再写内容和凭据，避免验证失败遗留半批对象。
use super::{Delta, equivalent, head, invalid, same, sql};
use crate::server::metadata::{fixed::Store, objects::Document};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::{collections::BTreeSet, fs::File, io};

// 源端已经持有业务锁或事务；获取 Metadata 锁不能反过来向源申请锁。
pub(crate) fn prepare_batch(changes: &[Delta<'_>]) -> io::Result<Option<String>> {
    validate_keys(changes)?;
    with_store(|db, dir| prepare_group(db, dir, changes))
}

// 无可信头或待决写入的键无需注销恢复点。原业务授权仍由写者完成。
pub(crate) fn prepare_deletion((kind, key): (&str, &str), source: impl FnOnce() -> io::Result<Value>) -> io::Result<()> {
    validate_part(kind)?;
    validate_part(key)?;
    with_store(|db, dir| {
        // 可信删除也是已知状态；同一锁内检查待决组，不把未结发布误认成未跟踪。
        let tracked: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM heads WHERE kind=?1 AND key=?2)
                    OR EXISTS(SELECT 1 FROM receipts WHERE kind=?1 AND key=?2)",
                [kind, key],
                crate::server::database::first_column,
            )
            .map_err(sql)?;
        if !tracked {
            return Ok(None);
        }
        let before = source()?;
        let deletion = Delta { kind, key, before: Some(&before), after: None };
        prepare_group(db, dir, &[deletion])
    })
    .map(drop)
}

fn with_store(prepare: impl FnOnce(&Connection, &File) -> io::Result<Option<String>>) -> io::Result<Option<String>> {
    // 首次正式引导成功才建立基线，不凭业务写者临时创建索引。
    let Some(mut store) = Store::existing()? else {
        return Ok(None);
    };
    store.with_objects(|store| {
        let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        let id = prepare(&tx, &store.objects)?;
        let committed = tx.commit().map_err(sql);
        committed?;
        Ok(id)
    })
}

// 主键属于逻辑数据，不接受重复成员；等价成员也不能为重复的目标键开例外。
fn validate_keys(changes: &[Delta<'_>]) -> io::Result<()> {
    let mut seen = BTreeSet::new();
    for delta in changes {
        validate_part(delta.kind)?;
        validate_part(delta.key)?;
        if !seen.insert((delta.kind, delta.key)) {
            return Err(invalid("业务事务包含重复的凭据键"));
        }
    }
    Ok(())
}

fn validate_part(part: &str) -> io::Result<()> {
    // 路径样式的逻辑键仍可合法存在；只排除不能作为完整文本标识的值。
    if part.is_empty() || part.contains('\0') {
        return Err(invalid("业务事务的凭据键无效"));
    }
    Ok(())
}

struct Pending {
    id: String,
    before: Option<String>,
    after: Option<String>,
}

impl Pending {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let id = row.get(0)?;
        let before = row.get(1)?;
        let after = row.get(2)?;
        Ok(Self { id, before, after })
    }
}

// 候选只借用源值。选定的规范后态才生成字节，未变成员不会重复生成恢复点。
struct Candidate<'a> {
    delta: &'a Delta<'a>,
    before: Option<String>,
    pending: Option<Pending>,
}

impl<'a> Candidate<'a> {
    // 只能从现有可信头出发；源值合法也不能代替它成为本次保存的前态。
    fn discover(db: &Connection, dir: &File, delta: &'a Delta<'a>) -> io::Result<Self> {
        let before = head(db, delta.kind, delta.key)?;
        if !same(dir, before.as_deref(), delta.before)? {
            return Err(invalid("源前态与可信版本不符"));
        }
        let pending = db
            .query_row("SELECT id,before,after FROM receipts WHERE kind=? AND key=?", [delta.kind, delta.key], Pending::from_row)
            .optional()
            .map_err(sql)?;
        Ok(Self { delta, before, pending })
    }

    // 重发只取回原凭据；另一个事务的键不能并入这一组，也不能接纳一半重试。
    fn check_retry(&self, dir: &File, id: &str) -> io::Result<()> {
        let pending = self.pending.as_ref().filter(|p| p.id == id).ok_or_else(|| invalid("待确认的事务范围不同"))?;
        if pending.before != self.before || !same(dir, pending.after.as_deref(), self.delta.after)? {
            return Err(invalid("待确认保存的内容已改变"));
        }
        Ok(())
    }

    // 验证原件引用的格式、摘要和所有权，不在这一步写入对象目录。
    fn validate(self, db: &Connection, dir: &File) -> io::Result<Prepared<'a>> {
        let after = self.delta.after.map(|v| Document::validate(db, dir, v)).transpose()?;
        Ok(Prepared { key: (self.delta.kind, self.delta.key), before: self.before, after })
    }
}

// 保留原顺序；去重集合只执行资格检查，不用于决定历史顺序。
fn prepare_group(db: &Connection, dir: &File, changes: &[Delta<'_>]) -> io::Result<Option<String>> {
    let candidates = changes
        .iter()
        .filter(|delta| !equivalent(delta.before, delta.after))
        .map(|delta| Candidate::discover(db, dir, delta))
        .collect::<io::Result<Vec<_>>>()?;
    if candidates.is_empty() {
        return Ok(None);
    }
    if let Some(pending) = candidates.iter().find_map(|c| c.pending.as_ref()) {
        check_retry(db, dir, (&pending.id, &candidates))?;
        return Ok(Some(pending.id.clone()));
    }
    publish_group(db, dir, candidates).map(Some)
}

// 不边核对边发布：后一个成员无法恢复时，前一个成员也不应留下文件。
fn publish_group(db: &Connection, dir: &File, candidates: Vec<Candidate<'_>>) -> io::Result<String> {
    let prepared = candidates.into_iter().map(|c| c.validate(db, dir)).collect::<io::Result<Vec<_>>>()?;
    let id = uuid::Uuid::new_v4().to_string();
    for change in prepared {
        change.publish((db, dir), &id)?;
    }
    Ok(id)
}

fn check_retry(db: &Connection, dir: &File, (id, candidates): (&str, &[Candidate<'_>])) -> io::Result<()> {
    // 对成员数和主键都要核对：重试既不能增加，也不能遗漏原组成员。
    let count: i64 = db.query_row("SELECT count(*) FROM receipts WHERE id=?", [id], |row| row.get(0)).map_err(sql)?;
    if count != candidates.len() as i64 {
        return Err(invalid("另一组保存仍待确认"));
    }
    candidates.iter().try_for_each(|candidate| candidate.check_retry(dir, id))
}

// 保留源写者给出的顺序。None 后态是 tombstone，不保存空 JSON 作为值。
struct Prepared<'a> {
    key: (&'a str, &'a str),
    before: Option<String>,
    after: Option<Document<'a>>,
}

impl Prepared<'_> {
    fn publish(self, (db, dir): (&Connection, &File), id: &str) -> io::Result<()> {
        // 文件及目录同步后才插入凭据；SQLite 回滚不会留下指向未发布内容的引用。
        let after = self.after.map(|document| document.publish(db, dir)).transpose()?;
        let inserted = db.execute(
            "INSERT INTO receipts(id,kind,key,before,after) VALUES(?,?,?,?,?)",
            params![id, self.key.0, self.key.1, self.before, after],
        );
        inserted.map(drop).map_err(sql)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_entire_group_before_publishing_any_document() -> io::Result<()> {
        // 夹具只在内存索引和临时目录内构造，不读取家目录或业务库。
        // 第一个成员本身合法；第二个成员格式无效时，不能在对象目录留下第一个成员。
        let dir = tempfile::tempdir()?;
        let objects = File::open(dir.path())?;
        let db = Connection::open_in_memory().map_err(sql)?;
        db.execute_batch(include_str!("../index.sql")).map_err(sql)?;
        let valid = json!({ "formatVersion": 1 });
        let unsupported = json!({ "formatVersion": 2 });
        let candidates = [
            Delta { kind: "config-game", key: "valid", before: None, after: Some(&valid) },
            Delta { kind: "config-game", key: "unsupported", before: None, after: Some(&unsupported) },
        ];
        assert!(prepare_group(&db, &objects, &candidates).is_err());
        assert!(dir.path().read_dir()?.next().is_none());
        Ok(())
    }
}
