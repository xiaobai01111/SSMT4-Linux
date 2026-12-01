//! 只初始化没有可信头的键。删除也是可信头，不能由默认值重新播种。
use super::super::{Item, Snapshot, directions, directory_imports, fixed::Store, objects, receipts};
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

#[derive(Clone, Copy)]
enum Baseline {
    First,
    Defaults,
    Imports,
}

// 普通首次播种不接管外盘路径，旧导入的单次迁入必须独立证明目录所有权。
impl Baseline {
    fn allows(self, item: &Item) -> bool {
        if item.kind == directory_imports::KIND {
            return matches!(self, Self::Imports) && directions::validate_target(item).is_ok();
        }
        match self {
            Self::First => true,
            Self::Defaults => initial_kind(&item.kind),
            Self::Imports => false,
        }
    }
}

fn write_baseline(store: &mut Store, snapshot: &mut Snapshot, scope: Baseline) -> io::Result<()> {
    let tx = store.db.transaction().map_err(sql)?;
    // 校验失败的一组证据整体跳过；每个通过的键先归档原件，再发布可信指针。
    for item in snapshot.items.iter().filter(|i| scope.allows(i)) {
        if blocked(snapshot, &item.kind, &item.key).is_some() || known(&tx, item)? {
            continue;
        }
        import_blobs((&tx, &store.objects), &mut snapshot.blobs, &item.value)?;
        let digest = objects::store_document(&tx, &store.objects, &item.value)?;
        receipts::advance(&tx, (&item.kind, &item.key), Some(&digest))?;
    }
    if matches!(scope, Baseline::Imports) {
        // 只迁入功能启用前已存在的、可证实的绑定。以后新出现的行须由写者回执或用户认可。
        super::save(&tx, "directoryImportBaseline", true)?;
    }
    let committed = tx.commit();
    committed.map_err(sql)
}

pub(in crate::server::metadata) fn seed(store: &mut Store, snapshot: &mut Snapshot, first: bool) -> io::Result<()> {
    // 与确认计划共用对象锁；事务提交之前不允许别的写者回收刚归档的原件。
    store.with_objects(|s| write_baseline(s, snapshot, if first { Baseline::First } else { Baseline::Defaults }))
}

pub(in crate::server::metadata) fn adopt_imports(store: &mut Store, snapshot: &mut Snapshot) -> io::Result<()> {
    if super::state::<bool>(&store.db, "directoryImportBaseline")?.is_some() || snapshot.rebuild.is_some() {
        return Ok(());
    }
    let find = |kind, key| snapshot.items.iter().find(|i| i.kind == kind && i.key == key).map(|i| &i.value);
    let Some(layout) = find("layout", "active") else { return Ok(()) };
    // 不从损坏数据库、未认可的位置或新的根自动接管既有用户数据。
    if find("database", "schema").is_none() || receipts::fingerprint(Some(layout))? != receipts::head(&store.db, "layout", "active")? {
        return Ok(());
    }
    store.with_objects(|s| write_baseline(s, snapshot, Baseline::Imports))
}
