//! 只初始化没有可信头的键。删除也是可信头，不能由默认值重新播种。
use super::super::{Item, Snapshot, fixed::Store, objects, receipts};
use super::{blocked, sql};
use rusqlite::Connection;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Seek},
};

pub(in crate::server::metadata) fn import_blobs(
    (db, dir): (&Connection, &File),
    blobs: &mut BTreeMap<String, File>,
    value: &Value,
) -> io::Result<()> {
    // 引用相同原件的项共用一份对象；移出快照句柄后不会重复写入。
    let mut ids = Vec::new();
    objects::references(value, &mut ids)?;
    // 使用采集时已打开的原件，不重新按路径定位；流式写入还会核对登记摘要。
    for (id, mut file) in ids.into_iter().filter_map(|id| {
        let source = blobs.remove(id);
        source.map(|file| (id, file))
    }) {
        file.rewind()?;
        objects::stream_expected(db, dir, (file, id))?;
    }
    Ok(())
}

/// 升级的首份扫描保留现有数据；随后只允许正式初始化器首次发布以下种类。
pub(in crate::server::metadata) fn initial_kind(kind: &str) -> bool {
    matches!(kind, "layout" | "database" | "download-history-state" | "config-global" | "migoto_global" | "migoto_importer_options")
        || super::super::resources::is_kind(kind)
}

fn known(db: &Connection, item: &Item) -> io::Result<bool> {
    let sql_text = "SELECT EXISTS(SELECT 1 FROM heads WHERE kind=? AND key=?)";
    let found = db.query_row(sql_text, [&item.kind, &item.key], |row| row.get(0));
    found.map_err(sql)
}

fn write_baseline(store: &mut Store, snapshot: &mut Snapshot, first: bool) -> io::Result<()> {
    let tx = store.db.transaction().map_err(sql)?;
    // 校验失败的一组证据整体跳过；每个通过的键先归档原件，再发布可信指针。
    for item in snapshot.items.iter().filter(|i| first || initial_kind(&i.kind)) {
        if blocked(snapshot, &item.kind, &item.key).is_some() || known(&tx, item)? {
            continue;
        }
        import_blobs((&tx, &store.objects), &mut snapshot.blobs, &item.value)?;
        let digest = objects::store_document(&tx, &store.objects, &item.value)?;
        receipts::advance(&tx, (&item.kind, &item.key), Some(&digest))?;
    }
    let committed = tx.commit();
    committed.map_err(sql)
}

pub(in crate::server::metadata) fn seed(store: &mut Store, snapshot: &mut Snapshot, first: bool) -> io::Result<()> {
    // 与确认计划共用对象锁；事务提交之前不允许别的写者回收刚归档的原件。
    store.with_objects(|s| write_baseline(s, snapshot, first))
}
