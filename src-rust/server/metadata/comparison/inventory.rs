//! 可信头、现场、备份和不可读项共同组成清单。单边缺失不能使稳定键从报告消失。
use super::super::{Item, Snapshot, fixed::Store, invalid, is_retired_kind, objects, sql};
use super::Key;
use crate::server::database::first_column;
use rusqlite::OptionalExtension;
use std::{collections::BTreeMap, io};

#[derive(Default)]
pub(super) struct Versions<'a> {
    pub(super) digest: Option<String>,
    pub(super) generation: i64,
    pub(super) actual: Option<&'a Item>,
    pub(super) backup: Option<&'a Item>,
    pub(super) unsupported: bool,
}

impl<'a> Versions<'a> {
    pub(super) fn observed(&self) -> Option<&'a serde_json::Value> {
        self.actual.map(|item| &item.value)
    }

    pub(super) fn saved(&self, store: &Store) -> io::Result<Option<serde_json::Value>> {
        if self.unsupported {
            return Err(invalid("可信头的版本或代次无效"));
        }
        self.digest.as_deref().map(|d| objects::document(store, d)).transpose()
    }

    fn observe(&mut self, item: &'a Item) -> io::Result<()> {
        // 同一稳定键有多个现场值，无法判断应覆盖哪份数据。
        if self.actual.replace(item).is_some() {
            return Err(invalid("现场存在重复的稳定键"));
        }
        Ok(())
    }
}

// 读取可信头时保留协议版本，数据库行与请求传入的业务键刻意分离。
pub(super) type Inventory<'a> = BTreeMap<Key, Versions<'a>>;

type Head = (Key, Option<String>, i64, i64);

fn head(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<Head>> {
    let kind: String = row.get(0)?;
    if is_retired_kind(&kind) {
        return Ok(None);
    }
    let key = (kind, row.get(1)?);
    let digest = row.get(2)?;
    let generation = row.get(3)?;
    let format = row.get(4)?;
    Ok(Some((key, digest, generation, format)))
}

fn trusted<'a>(store: &Store) -> io::Result<Inventory<'a>> {
    let mut query = store.db.prepare("SELECT kind,key,current,generation,format FROM heads").map_err(sql)?;
    let heads = query.query_map([], head).map_err(sql)?;
    let mut entries = Inventory::new();
    for entry in heads.filter_map(Result::transpose) {
        let (key, digest, generation, format) = entry.map_err(sql)?;
        // 保留无法解释的键；它既不能变成删除凭据，也不应遮住其他游戏的候选。
        entries.insert(key, Versions { digest, generation, unsupported: format != 1 || generation < 1, ..Versions::default() });
    }
    Ok(entries)
}

// 只有当前可信副本损坏时才查询历史指针；不可解释的历史行不得影响正常扫描。
pub(super) fn previous(store: &Store, (kind, key): (&str, &str), (current, generation): (&str, i64)) -> io::Result<Option<String>> {
    const QUERY: &str =
        "SELECT previous FROM heads WHERE kind=?1 AND key=?2 AND current=?3 AND generation=?4 AND format=1 AND previous!=current";
    store.db.query_row(QUERY, (kind, key, current, generation), first_column).optional().map_err(sql)
}

/// 当前项与可信头任一侧存在即进入对比；只有问题或旧备份的键也要可见。
pub(super) fn load<'a>(store: &Store, s: &'a Snapshot) -> io::Result<Inventory<'a>> {
    let mut entries = trusted(store)?;
    // 旧版全局设置和历史只供查档；它们即使缺失也不是新的恢复候选。
    for item in s.items.iter().filter(|i| !is_retired_kind(&i.kind)) {
        entries.entry((item.kind.clone(), item.key.clone())).or_default().observe(item)?;
    }
    for item in s.backups.iter().filter(|i| !is_retired_kind(&i.kind)) {
        // 备份候选没有当前世代，不把它合并成现场对象或可信头。
        entries.entry((item.kind.clone(), item.key.clone())).or_default().backup = Some(item);
    }
    for (kind, key, _) in s.issues.iter().filter(|(kind, _, _)| !is_retired_kind(kind)) {
        entries.entry((kind.clone(), key.clone())).or_default();
    }
    Ok(entries)
}
