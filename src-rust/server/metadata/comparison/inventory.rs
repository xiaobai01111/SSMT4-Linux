//! 可信头、现场、备份和不可读项共同组成清单。单边缺失不能使稳定键从报告消失。
use super::super::{Item, Snapshot, fixed::Store, invalid, sql};
use super::Key;
use std::{collections::BTreeMap, io};

#[derive(Default)]
pub(super) struct Versions<'a> {
    pub(super) digest: Option<String>,
    pub(super) generation: i64,
    pub(super) actual: Option<&'a Item>,
    pub(super) backup: Option<&'a Item>,
}

// 读取可信头时保留协议版本，数据库行与请求传入的业务键刻意分离。
pub(super) type Inventory<'a> = BTreeMap<Key, Versions<'a>>;

type Head = (Key, Option<String>, i64, i64);

fn head(row: &rusqlite::Row<'_>) -> rusqlite::Result<Head> {
    let key = (row.get(0)?, row.get(1)?);
    let digest = row.get(2)?;
    let generation = row.get(3)?;
    let format = row.get(4)?;
    Ok((key, digest, generation, format))
}

fn trusted<'a>(store: &Store) -> io::Result<Inventory<'a>> {
    let mut query = store.db.prepare("SELECT kind,key,current,generation,format FROM heads").map_err(sql)?;
    let heads = query.query_map([], head).map_err(sql)?;
    let mut entries = Inventory::new();
    for entry in heads {
        let (key, digest, generation, format) = entry.map_err(sql)?;
        // 未知协议不是没有可信头；停止比较，防止后续用空记录替换。
        if format != 1 {
            return Err(invalid("未知可信头版本"));
        }
        entries.insert(key, Versions { digest, generation, ..Versions::default() });
    }
    Ok(entries)
}

/// 当前项与可信头任一侧存在即进入对比；只有问题或旧备份的键也要可见。
pub(super) fn load<'a>(store: &Store, s: &'a Snapshot) -> io::Result<Inventory<'a>> {
    let mut entries = trusted(store)?;
    for item in &s.items {
        let side = entries.entry((item.kind.clone(), item.key.clone())).or_default();
        // 同一键有两个现场值时没有可授权的覆盖方向，拒绝整次比较。
        if side.actual.replace(item).is_some() {
            return Err(invalid("现场存在重复的稳定键"));
        }
    }
    for item in &s.backups {
        // 备份候选没有当前世代，不把它合并成现场对象或可信头。
        entries.entry((item.kind.clone(), item.key.clone())).or_default().backup = Some(item);
    }
    for (kind, key, _) in &s.issues {
        entries.entry((kind.clone(), key.clone())).or_default();
    }
    Ok(entries)
}
