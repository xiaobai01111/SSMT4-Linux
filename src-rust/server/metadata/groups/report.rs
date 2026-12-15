//! 展示只读凭据证据；事务号和两个候选摘要只参与分组身份，不交给页面。
use super::{Connection, Evidence, Group, Observed, Readback, Readings, Record, Snapshot, Store, objects, readings, sql};
use std::{collections::BTreeMap, io};

pub(in crate::server::metadata) const CONFLICT: &str = "conflict";
pub(in crate::server::metadata) const UNAVAILABLE: &str = "unavailable";
pub(in crate::server::metadata) const AWAITING_CHECK: &str = "awaitingCheck";

#[derive(Clone)]
pub(in crate::server::metadata) struct Member {
    pub group: String,
    pub state: &'static str,
}

type Key = (String, String);

// 按稳定键而不是 rowid 编码成员；历史结算顺序仍由 Group::load 保留。
fn index(db: &Connection) -> io::Result<BTreeMap<String, Vec<Record>>> {
    let mut statement = db.prepare("SELECT kind,key,before,after,id FROM receipts ORDER BY kind,key").map_err(sql)?;
    let mut rows = statement.query([]).map_err(sql)?;
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    // 只将仍被保护的成员加入索引；不会因同组有退役记录而留下空组。
    while let Some(row) = rows.next().map_err(sql)? {
        if let Some(record) = Record::from_row(row).map_err(sql)? {
            let id: String = row.get(4).map_err(sql)?;
            groups.entry(id).or_default().push(record);
        }
    }
    Ok(groups)
}

fn by_key<T: Clone>(groups: BTreeMap<String, Vec<Record>>, member: impl Fn(&Group<'_>, String) -> T) -> io::Result<BTreeMap<Key, T>> {
    let mut result = BTreeMap::new();
    for (id, records) in groups {
        let group = Group { id: &id, records };
        // 标识根据完整保护成员产生，不会在多个键上给出不一致的组选项。
        let identity = objects::digest(&serde_json::to_vec(&(&id, &group.records))?);
        let value = member(&group, identity);
        let mut records = group.records;
        // index 只从实际的受保护成员创建组。
        let last = records.pop().expect("受保护的凭据组非空");
        result.extend(records.into_iter().map(|record| ((record.kind, record.key), value.clone())));
        result.insert((last.kind, last.key), value);
    }
    Ok(result)
}

/// 计划锁内只复核完整成员身份，不依赖当时是否能读取业务源。
pub(in crate::server::metadata) fn receipt_groups(db: &Connection) -> io::Result<BTreeMap<Key, String>> {
    by_key(index(db)?, |_, identity| identity)
}

pub(in crate::server::metadata) fn receipt_members(
    store: &Store,
    snapshot: &Snapshot,
    database_only: bool,
) -> io::Result<BTreeMap<Key, Member>> {
    members(Evidence { db: &store.db, dir: &store.objects }, snapshot, database_only)
}

fn members(evidence: Evidence<'_>, snapshot: &Snapshot, database_only: bool) -> io::Result<BTreeMap<Key, Member>> {
    let groups = index(evidence.db)?;
    if groups.is_empty() {
        return Ok(BTreeMap::new());
    }
    let observed = Observed::new(evidence, snapshot, database_only);
    by_key(groups, |group, identity| Member { group: identity, state: member_state(evidence, observed, group) })
}

fn member_state(evidence: Evidence<'_>, observed: Observed<'_>, group: &Group<'_>) -> &'static str {
    let relocating = group.includes_layout();
    // 完整前态或后态仍待宿主结算；只读报告不抢先改变可信头。
    let result = readings(evidence, group, Readback::Interrupted { observed, relocating });
    match result {
        Ok(Readings::Before | Readings::After) => AWAITING_CHECK,
        Ok(Readings::Conflict) if confirmable_conflict(observed, group, relocating) => CONFLICT,
        _ => UNAVAILABLE,
    }
}

fn confirmable_conflict(observed: Observed<'_>, group: &Group<'_>, relocating: bool) -> bool {
    // 混合布局不能跨卷授权；布局也不能和其他键一起提交手动计划。
    !observed.layout_changed
        && !(relocating && group.records.len() > 1)
        // 业务库未获授权时，横跨该库的整组不能通过其他成员的读数单独结算。
        && (observed.snapshot.database_file.is_some() || !group.records.iter().any(|r| super::business_db::is_kind(&r.kind)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::metadata::{Item, business_db, receipts, witness::ObjectDirectory};
    use serde_json::{Value, json};

    const PROFILE: &str = "game_launch_profiles";
    const CONFIG: &str = "config-game";

    fn value(n: u32) -> Value {
        json!({"formatVersion": 1, "value": n})
    }

    fn profile_value(n: u32) -> Value {
        json!({"formatVersion":1, "gameId":"saved", "profile":{"info":{"name":n.to_string()}}})
    }

    fn item(kind: &str, key: &str, value: Value) -> Item {
        Item { kind: kind.into(), key: key.into(), value }
    }

    // 两个稳定哨兵分别代表活动布局与可读业务库，不能互相替代。
    fn snapshot(layout: Value) -> Snapshot {
        Snapshot {
            items: vec![item("layout", "active", layout), item(business_db::KIND, business_db::KEY, business_db::schema_value())],
            database_file: Some((1, 1)),
            ..Snapshot::default()
        }
    }

    fn receipt(db: &Connection, id: &str, (kind, key, before, after): (&str, &str, Option<&str>, Option<&str>)) -> io::Result<()> {
        let inserted = db.execute("INSERT INTO receipts VALUES(?,?,?,?,?)", (id, kind, key, before, after));
        inserted.map(drop).map_err(sql)
    }

    #[test]
    fn read_only_receipt_members_distinguish_verified_absence_from_unknown_sources() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        // 使用私有对象目录，后续文件删除只影响本次检查夹具。
        let dir = &ObjectDirectory::temporary(directory.path())?;
        let db = &Connection::open_in_memory().map_err(sql)?;
        db.execute_batch(include_str!("../index.sql")).map_err(sql)?;
        let evidence = Evidence { db, dir };
        let layout = value(0);
        let location = objects::store_document(db, dir, &layout)?;
        let old = objects::store_document(db, dir, &profile_value(1))?;
        let new = objects::store_document(db, dir, &profile_value(2))?;
        let addition = objects::store_document(db, dir, &value(3))?;
        receipts::point(db, ("layout", "active"), Some(&location))?;
        receipts::point(db, (PROFILE, "saved"), Some(&old))?;
        // 同一笔保全组包含现有业务配置和尚未登记的新建文件。
        receipt(db, "mixed", (PROFILE, "saved", Some(&old), Some(&new)))?;
        receipt(db, "mixed", (CONFIG, "new", None, Some(&addition)))?;

        let profile = (PROFILE.to_owned(), "saved".to_owned());
        let config = (CONFIG.to_owned(), "new".to_owned());
        let mut observed = snapshot(layout.clone());
        observed.items.push(item(PROFILE, "saved", profile_value(1)));
        assert_eq!(members(evidence, &observed, false)?[&config].state, AWAITING_CHECK);

        // 库内项目在后态；同事务的新建文件未出现但确实读过该域。
        observed.items.last_mut().unwrap().value = profile_value(2);
        let mixed = members(evidence, &observed, false)?;
        assert_eq!(mixed[&profile].state, CONFLICT);
        assert_eq!(mixed[&config].state, CONFLICT);
        assert_eq!(mixed[&profile].group, mixed[&config].group);
        // 局限于业务库的检查不能使用未访问文件域的缺失作为证据。
        assert_eq!(members(evidence, &observed, true)?[&profile].state, UNAVAILABLE);

        observed.items.push(item(CONFIG, "new", value(3)));
        assert_eq!(members(evidence, &observed, false)?[&config].state, AWAITING_CHECK);
        observed.items.last_mut().unwrap().value = value(4);
        assert_eq!(members(evidence, &observed, false)?[&profile].state, CONFLICT);
        // 局部 SQLite 读取失败会取消整组冲突资格，即使配置文件本身可读取。
        observed.issues.push((business_db::KIND.into(), business_db::KEY.into(), "partial SQLite projection".into()));
        assert_eq!(members(evidence, &observed, false)?[&config].state, UNAVAILABLE);
        observed.issues.clear();
        // 布局改变后原来的写入授权不能复用到当前目录。
        observed.items[0].value = value(5);
        assert_eq!(members(evidence, &observed, false)?[&config].state, UNAVAILABLE);
        observed.items[0].value = layout;

        // 后态对象不可读，与实际读取到了第三值不是同一种可授权异常。
        std::fs::remove_file(directory.path().join(addition))?;
        assert_eq!(members(evidence, &observed, false)?[&profile].state, UNAVAILABLE);
        // 状态受对象可用性影响，但计划锁内复核的是同一组身份。
        assert_eq!(receipt_groups(db)?[&profile], mixed[&profile].group);
        Ok(())
    }

    #[test]
    fn receipt_identity_excludes_retired_members_but_covers_every_protected_candidate() -> io::Result<()> {
        let db = &Connection::open_in_memory().map_err(sql)?;
        db.execute_batch(include_str!("../index.sql")).map_err(sql)?;
        receipt(db, "mixed", (PROFILE, "sav", None, None))?;
        receipt(db, "mixed", (PROFILE, "new", None, None))?;
        let original = receipt_groups(db)?;
        receipt(db, "mixed", ("download-history", "retired", None, None))?;
        assert_eq!(receipt_groups(db)?, original);
        // 即使修改的是另一个成员，原组的计划见证也必须随之失效。
        let object = db.execute("INSERT INTO objects VALUES('candidate',1,1)", []);
        object.map_err(sql)?;
        let updated = db.execute("UPDATE receipts SET after='candidate' WHERE key='new'", []);
        updated.map_err(sql)?;
        assert_ne!(receipt_groups(db)?[&(PROFILE.into(), "sav".into())], original[&(PROFILE.into(), "sav".into())]);
        Ok(())
    }
}
