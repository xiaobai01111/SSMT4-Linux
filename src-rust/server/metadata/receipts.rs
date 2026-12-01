//! 业务锁先于恢复库锁；提交凭据只比较这一项的前态与回读值，不认可旁支变化。
use super::{fixed::Store, objects, sql};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::io;

// 摘要只标识规范 JSON；二进制原件单独流式核验，不混入业务值。
pub(super) fn fingerprint(v: Option<&Value>) -> io::Result<Option<String>> {
    v.map(|v| serde_json::to_vec(v).map(|v| objects::digest(&v))).transpose().map_err(Into::into)
}

// 没有行和可信删除都没有内容对象；代次仍由 heads 保留。
pub(super) fn head(db: &Connection, kind: &str, key: &str) -> io::Result<Option<String>> {
    lookup(db, "SELECT current FROM heads WHERE kind=? AND key=?", [kind, key]).map(Option::flatten)
}

// 只有“没有行”转换为缺失；SQLite 读取和列类型错误继续上报。
fn lookup<T: rusqlite::types::FromSql>(db: &Connection, query: &str, key: [&str; 2]) -> io::Result<Option<T>> {
    let row = db.query_row(query, key, |r| r.get(0));
    row.optional().map_err(sql)
}

/// 多阶段注销恢复原业务日志时，仅取原来为这个键准备的删除凭据。
pub(crate) fn prepared_deletion(kind: &str, key: &str) -> io::Result<Option<String>> {
    let Some(store) = Store::existing()? else {
        return Ok(None);
    };
    lookup(&store.db, "SELECT id FROM receipts WHERE kind=? AND key=? AND after IS NULL", [kind, key])
}

/// 业务调用点只提供本次保存的逻辑主键，不传入位置或对象路径。
pub(crate) fn prepare_change((kind, key): (&str, &str), before: Option<&Value>, after: Option<&Value>) -> io::Result<Option<String>> {
    super::prepare_batch(&[super::Delta { kind, key, before, after }])
}

// 可信指针与只读历史必须随所属事务一并提交；旧上一代等提交后才可回收。
pub(super) fn advance(db: &Connection, (kind, key): (&str, &str), target: Option<&str>) -> io::Result<Option<String>> {
    let old = point(db, (kind, key), target)?;
    if super::history::is_kind(kind) {
        archive(db, (kind, key), target)?;
    }
    Ok(old)
}

// 重建后的活动历史可以为空，但不能为此在原有只读档案中虚构一次用户删除。
pub(super) fn point(db: &Connection, (kind, key): (&str, &str), target: Option<&str>) -> io::Result<Option<String>> {
    let old = lookup(db, "SELECT previous FROM heads WHERE kind=? AND key=?", [kind, key])?.flatten();
    const ADVANCE: &str = "INSERT INTO heads(kind,key,current,generation) VALUES(?1,?2,?3,1)
         ON CONFLICT(kind,key) DO UPDATE SET previous=current,current=excluded.current,
         generation=generation+1,result='consistent' WHERE current IS NOT excluded.current";
    let moved = db.execute(ADVANCE, params![kind, key, target]).map_err(sql)?;
    Ok(old.filter(|_| moved != 0))
}

fn archive(db: &Connection, (kind, key): (&str, &str), target: Option<&str>) -> io::Result<()> {
    // 历史顺序属于宿主索引；从不把这些行写回活动业务库。
    let inserted = db.execute("INSERT OR IGNORE INTO archive(kind,key,digest) VALUES(?,?,?)", params![kind, key, target]);
    inserted.map(drop).map_err(sql)
}

/// 源提交之后只暴露固定诊断；底层错误可能携带本机路径或私有业务值。
pub(crate) fn unprotected(_cause: io::Error) -> io::Error {
    io::Error::other(crate::UiIssue::new("METADATA_SAVE_UNPROTECTED", "数据已保存，恢复点尚未确认；请重新校验，不要重复保存"))
}

/// 没有准备凭据表示此调用未受跟踪，不把一次普通回读误认成业务提交。
pub(crate) fn finish(change: Option<String>, actual: Option<&Value>) -> io::Result<()> {
    let Some(id) = change else {
        return Ok(());
    };
    super::groups::finish_one(&id, actual).map_err(unprotected)
}
