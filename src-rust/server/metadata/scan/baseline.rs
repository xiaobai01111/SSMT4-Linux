//! 只初始化没有可信头的键。删除也是可信头，不能由默认值重新播种。
use super::super::{
    Item, Snapshot, configuration, directions, directory_imports, fixed::Store, is_retired_kind, objects, rebuild::Origin, receipts,
    resources, witness::ObjectDirectory,
};
use super::{blocked, sql};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Seek},
};

pub(in crate::server::metadata) fn import_blobs(
    (db, dir): (&Connection, &ObjectDirectory),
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
    matches!(kind, "layout" | "database" | "migoto_global" | "migoto_importer_options") || super::super::resources::is_kind(kind)
}

fn known(db: &Connection, (kind, key): (&str, &str)) -> io::Result<bool> {
    const SQL: &str = "SELECT EXISTS(SELECT 1 FROM heads WHERE kind=?1 AND key=?2)
        OR EXISTS(SELECT 1 FROM receipts WHERE kind=?1 AND key=?2)";
    db.query_row(SQL, [kind, key], crate::server::database::first_column).map_err(sql)
}

#[derive(Clone, Copy)]
enum Baseline {
    First,
    Defaults { resources_ready: bool },
    Imports,
}

// 普通首次播种不接管外盘路径，旧导入的单次迁入必须独立证明目录所有权。
impl Baseline {
    fn allows(self, item: &Item) -> bool {
        if is_retired_kind(&item.kind) {
            return false;
        }
        if item.kind == directory_imports::KIND {
            return matches!(self, Self::Imports) && directions::validate_target(item).is_ok();
        }
        match self {
            Self::First => true,
            Self::Defaults { resources_ready } => initial_kind(&item.kind) && (resources_ready || !resources::is_kind(&item.kind)),
            Self::Imports => false,
        }
    }
}

fn write_baseline(store: &mut Store, snapshot: &mut Snapshot, scope: Baseline) -> io::Result<()> {
    let tx = store.db.transaction().map_err(sql)?;
    // 校验失败的一组证据整体跳过；每个通过的键先归档原件，再发布可信指针。
    for item in snapshot.items.iter().filter(|i| scope.allows(i)) {
        let key = (item.kind.as_str(), item.key.as_str());
        if blocked(snapshot, key.0, key.1).is_some() || known(&tx, key)? {
            continue;
        }
        import_blobs((&tx, &store.objects), &mut snapshot.blobs, &item.value)?;
        let digest = objects::store_document(&tx, &store.objects, &item.value)?;
        receipts::point(&tx, (&item.kind, &item.key), Some(&digest))?;
    }
    if matches!(scope, Baseline::Imports) {
        // 只迁入功能启用前已存在的、可证实的绑定。以后新出现的行须由写者回执或用户认可。
        super::save(&tx, "directoryImportBaseline", true)?;
    }
    let committed = tx.commit();
    committed.map_err(sql)
}

pub(in crate::server::metadata) fn seed(store: &mut Store, snapshot: &mut Snapshot) -> io::Result<()> {
    // 与确认计划共用对象锁；事务提交之前不允许别的写者回收刚归档的原件。
    store.with_objects(|s| write_baseline(s, snapshot, Baseline::First))
}

// 资源引导未执行时只能认可本轮由正式引导完成的非资源默认值。
pub(in crate::server::metadata) fn seed_defaults(store: &mut Store, snapshot: &mut Snapshot, resources_ready: bool) -> io::Result<()> {
    store.with_objects(|s| write_baseline(s, snapshot, Baseline::Defaults { resources_ready }))
}

pub(in crate::server::metadata) fn adopt_imports(store: &mut Store, snapshot: &mut Snapshot) -> io::Result<()> {
    // 当前结构没有业务行时也要结束一次性导入，避免以后把新出现的绑定误作升级遗留。
    if super::state::<bool>(&store.db, "directoryImportBaseline")?.is_some() || !matches!(snapshot.rebuild, None | Some(Origin::Reset)) {
        return Ok(());
    }
    if captured(snapshot, "database", "schema").is_none() || !original_layout(&store.db, snapshot)? {
        return Ok(());
    }
    store.with_objects(|s| write_baseline(s, snapshot, Baseline::Imports))
}

const HOME_GAMES_BASELINE: &str = "homeGamesBaseline";

// 只有当前布局和原可信布局匹配时，活动目录才能帮助播种升级基线。
fn original_layout(db: &Connection, snapshot: &Snapshot) -> io::Result<bool> {
    let Some(layout) = captured(snapshot, "layout", "active") else { return Ok(false) };
    Ok(receipts::fingerprint(Some(layout))? == receipts::head(db, "layout", "active")?)
}

fn captured<'a>(snapshot: &'a Snapshot, kind: &str, key: &str) -> Option<&'a Value> {
    snapshot.items.iter().find(|item| item.kind == kind && item.key == key).map(|item| &item.value)
}

pub(in crate::server::metadata) fn adopt_home_games(store: &mut Store, snapshot: &Snapshot) -> io::Result<()> {
    if super::state::<bool>(&store.db, HOME_GAMES_BASELINE)?.is_some() {
        return Ok(());
    }
    store.with_objects(|store| migrate_home_games(store, snapshot))
}

fn migrate_home_games(store: &mut Store, snapshot: &Snapshot) -> io::Result<()> {
    use configuration::{HOME, HOME_KEY, LEGACY_GLOBAL};
    let tx = store.db.transaction().map_err(sql)?;
    if known(&tx, (HOME, HOME_KEY))? {
        return finish_home_games(tx, &store.objects, None);
    }
    // 区分从未记录的头与可信删除：后者不授权从现场接管。
    let old: Option<Option<String>> = tx
        .query_row("SELECT current FROM heads WHERE kind=?1 AND key=?2", [LEGACY_GLOBAL, HOME_KEY], crate::server::database::first_column)
        .optional()
        .map_err(sql)?;
    if let Some(digest) = old {
        let legacy = digest.as_deref().and_then(|d| checked_home_games(&tx, &store.objects, d));
        return finish_home_games(tx, &store.objects, legacy.as_ref());
    }
    // 没有旧头时只从已核实的原布局迁入正式读到的非空关联。
    if !original_layout(&tx, snapshot)? || blocked(snapshot, HOME, HOME_KEY).is_some() {
        return Ok(());
    }
    finish_home_games(tx, &store.objects, captured(snapshot, HOME, HOME_KEY))
}

fn checked_home_games(db: &Connection, dir: &ObjectDirectory, digest: &str) -> Option<Value> {
    // 旧对象不完整时不迁入任何数据，也不以未验证的现场替代旧可信头。
    match objects::complete(db, dir, digest) {
        Ok(value) => configuration::from_legacy_global(value),
        Err(_) => None,
    }
}

// 新可信头和迁入标记必须原子提交，避免下一次启动按不同现场重选基线。
fn finish_home_games(tx: rusqlite::Transaction<'_>, dir: &ObjectDirectory, value: Option<&Value>) -> io::Result<()> {
    if let Some(value) = value {
        let digest = objects::store_document(&tx, dir, value)?;
        receipts::point(&tx, (configuration::HOME, configuration::HOME_KEY), Some(&digest))?;
    }
    super::save(&tx, HOME_GAMES_BASELINE, true)?;
    let committed = tx.commit();
    committed.map_err(sql)
}
