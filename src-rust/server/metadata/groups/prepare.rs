//! 在对象目录锁内核对完整候选组，再写内容和凭据，避免验证失败遗留半批对象。
use super::{Delta, Evidence, equivalent, head, invalid, sql};
use crate::server::metadata::{fixed::Store, is_retired_kind, objects::Document, witness::ObjectDirectory};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::{collections::BTreeSet, io};

// 源端已经持有业务锁或事务；获取 Metadata 锁不能反过来向源申请锁。
pub(crate) fn prepare_batch(changes: &[Delta<'_>]) -> io::Result<Option<String>> {
    if changes.iter().all(|delta| is_retired_kind(delta.kind)) {
        return Ok(None);
    }
    validate_keys(changes)?;
    with_store(|db, dir| prepare_group(db, dir, changes))
}

// 无可信头或待决写入的键无需注销恢复点。原业务授权仍由写者完成。
pub(crate) fn prepare_deletion((kind, key): (&str, &str), source: impl FnOnce() -> io::Result<Value>) -> io::Result<()> {
    if is_retired_kind(kind) {
        return Ok(());
    }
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

fn with_store(operation: impl FnOnce(&mut Connection, &ObjectDirectory) -> io::Result<Option<String>>) -> io::Result<Option<String>> {
    // 首次正式引导成功才建立基线，不凭业务写者临时创建索引。
    let Some(mut store) = Store::existing()? else {
        return Ok(None);
    };
    store.with_objects(|store| operation(&mut store.db, &store.objects))
}

// 主键属于逻辑数据，不接受重复成员；等价成员也不能为重复的目标键开例外。
fn validate_keys(changes: &[Delta<'_>]) -> io::Result<()> {
    let mut seen = BTreeSet::new();
    for delta in changes.iter().filter(|delta| !is_retired_kind(delta.kind)) {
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
    fn discover(db: &Connection, dir: &ObjectDirectory, delta: &'a Delta<'a>) -> io::Result<Self> {
        let before = head(db, delta.kind, delta.key)?;
        let evidence = Evidence { db, dir };
        if !evidence.same((delta.kind, delta.key), before.as_deref(), delta.before)? {
            return Err(invalid("源前态与可信版本不符"));
        }
        let pending = db
            .query_row("SELECT id,before,after FROM receipts WHERE kind=? AND key=?", [delta.kind, delta.key], Pending::from_row)
            .optional()
            .map_err(sql)?;
        Ok(Self { delta, before, pending })
    }

    // 重发只取回原凭据；另一个事务的键不能并入这一组，也不能接纳一半重试。
    fn check_retry(&self, db: &Connection, dir: &ObjectDirectory, id: &str) -> io::Result<()> {
        let pending = self.pending.as_ref().filter(|p| p.id == id).ok_or_else(|| invalid("待确认的事务范围不同"))?;
        let evidence = Evidence { db, dir };
        let key = (self.delta.kind, self.delta.key);
        if pending.before != self.before || !evidence.same(key, pending.after.as_deref(), self.delta.after)? {
            return Err(invalid("待确认保存的内容已改变"));
        }
        Ok(())
    }

    // 验证原件引用的格式、摘要和所有权，不在这一步写入对象目录。
    fn validate(self, db: &Connection, dir: &ObjectDirectory) -> io::Result<Prepared<'a>> {
        let after = self.delta.after.map(|v| Document::validate(db, dir, v)).transpose()?;
        Ok(Prepared { key: (self.delta.kind, self.delta.key), before: self.before, after })
    }
}

// 保留原顺序；去重集合只执行资格检查，不用于决定历史顺序。
fn prepare_group(db: &mut Connection, dir: &ObjectDirectory, changes: &[Delta<'_>]) -> io::Result<Option<String>> {
    let snapshot = db.transaction().map_err(sql)?;
    // 候选读取共用一个快照；随后会用同一连接的版本检查从读到写的间隙。
    let version = data_version(&snapshot)?;
    let candidates = changes
        .iter()
        .filter(|delta| !is_retired_kind(delta.kind) && !equivalent(delta.before, delta.after))
        .map(|delta| Candidate::discover(&snapshot, dir, delta))
        .collect::<io::Result<Vec<_>>>()?;
    if candidates.is_empty() {
        // 等价值不需要凭据，也不能让发布产生没有成员的组。
        return Ok(None);
    }
    if let Some(pending) = candidates.iter().find_map(|c| c.pending.as_ref()) {
        check_retry(&snapshot, dir, (&pending.id, &candidates))?;
        return Ok(Some(pending.id.clone()));
    }
    let prepared = candidates.into_iter().map(|c| c.validate(&snapshot, dir)).collect::<io::Result<Vec<_>>>()?;
    let checked = snapshot.commit();
    checked.map_err(sql)?;
    publish_group(db, dir, (version, prepared)).map(Some)
}

fn data_version(db: &Connection) -> io::Result<i64> {
    let version = db.pragma_query_value(None, "data_version", crate::server::database::first_column);
    version.map_err(sql)
}

// 对象意图独立持久化；它不是业务回执，既不移动可信头，也不授权源写入。
fn publish_group(db: &mut Connection, dir: &ObjectDirectory, (version, prepared): (i64, Vec<Prepared<'_>>)) -> io::Result<String> {
    let mut members = Vec::with_capacity(prepared.len());
    for change in prepared {
        let staged = change.after.map(|document| document.stage_receipt(db, dir)).transpose()?;
        members.push((change.key, change.before, staged));
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    // 同一连接写入自身意图不会改变 data_version；其他连接改过索引则需重新核对整组。
    if data_version(&tx)? != version {
        return Err(invalid("恢复索引在准备保存时已改变，请重新核对"));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let insert = "INSERT INTO receipts(id,kind,key,before,after) VALUES(?,?,?,?,?)";
    for (key, before, staged) in members {
        // 成员登记共享同一写事务；提交前这些摘要都还不能用于对账。
        let after = staged.map(|object| object.register(&tx, dir)).transpose()?;
        let inserted = tx.execute(insert, params![id, key.0, key.1, before, after]);
        inserted.map_err(sql)?;
    }
    let committed = tx.commit();
    committed.map_err(sql)?;
    Ok(id)
}

fn check_retry(db: &Connection, dir: &ObjectDirectory, (id, candidates): (&str, &[Candidate<'_>])) -> io::Result<()> {
    // 对成员数和主键都要核对：重试既不能增加，也不能遗漏原组成员。
    let active = super::Group::load(db, id)?;
    if active.records.len() != candidates.len() {
        return Err(invalid("另一组保存仍待确认"));
    }
    candidates.iter().try_for_each(|candidate| candidate.check_retry(db, dir, id))
}

// 保留源写者给出的顺序。None 后态是 tombstone，不保存空 JSON 作为值。
struct Prepared<'a> {
    key: (&'a str, &'a str),
    before: Option<String>,
    after: Option<Document<'a>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::metadata::objects;
    use serde_json::json;

    #[test]
    fn rejects_entire_group_before_publishing_any_document() -> io::Result<()> {
        // 夹具只在内存索引和临时目录内构造，不读取家目录或业务库。
        // 第一个成员本身合法；第二个成员格式无效时，不能在对象目录留下第一个成员。
        let dir = tempfile::tempdir()?;
        let objects = ObjectDirectory::temporary(dir.path())?;
        let mut db = Connection::open_in_memory().map_err(sql)?;
        db.execute_batch(include_str!("../index.sql")).map_err(sql)?;
        let valid = json!({ "formatVersion": 1 });
        let unsupported = json!({ "formatVersion": 2 });
        let candidates = [
            Delta { kind: "config-game", key: "valid", before: None, after: Some(&valid) },
            Delta { kind: "config-game", key: "unsupported", before: None, after: Some(&unsupported) },
        ];
        assert!(prepare_group(&mut db, &objects, &candidates).is_err());
        assert!(dir.path().read_dir()?.next().is_none());
        Ok(())
    }

    #[test]
    fn failed_ownership_intent_never_publishes_the_object_or_receipt() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let objects = ObjectDirectory::temporary(dir.path())?;
        let mut db = Connection::open_in_memory().map_err(sql)?;
        db.execute_batch(include_str!("../index.sql")).map_err(sql)?;
        db.execute_batch("CREATE TRIGGER deny BEFORE INSERT ON state BEGIN SELECT RAISE(ABORT,'no intent'); END").map_err(sql)?;
        let value = json!({ "formatVersion": 1, "value": "new" });
        let changes = [Delta { kind: "config-game", key: "new", before: None, after: Some(&value) }];
        assert!(prepare_group(&mut db, &objects, &changes).is_err());
        assert!(dir.path().read_dir()?.next().is_none());
        let receipts = db.query_row("SELECT count(*) FROM receipts", [], |r| r.get::<_, i64>(0)).map_err(sql)?;
        assert_eq!(receipts, 0);
        db.execute_batch("DROP TRIGGER deny").map_err(sql)?;
        let group = prepare_group(&mut db, &objects, &changes)?.unwrap();
        let after: String = db.query_row("SELECT after FROM receipts WHERE id=?", [group], |r| r.get(0)).map_err(sql)?;
        assert_eq!(serde_json::from_reader::<_, Value>(objects::registered(&db, &objects, &after)?)?, value);
        Ok(())
    }
}
