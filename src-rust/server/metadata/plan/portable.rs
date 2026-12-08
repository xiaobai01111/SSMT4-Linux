//! 外部选择只有与本机索引、活动布局和原文件一起验证后，才能交给普通恢复计划。
use super::{selection, *};
use crate::server::filesystem::locations;
use serde::{Deserialize, Serialize};

pub(super) const SOURCE: &str = "portable";
const HOME: (&str, &str) = (configuration::HOME, configuration::HOME_KEY);
const LAYOUT: (&str, &str) = ("layout", "active");

// 绑定用于执行端重新授权；既不信任外部载荷中的路径，也不用确认码代替见证。
#[derive(PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub destination: String,
    pub original: String,
}

fn head(db: &Connection, key: (&str, &str)) -> io::Result<(Option<String>, i64)> {
    // 无可信头等于零代次；存在未知格式或非法代次时绝不能当成未初始化。
    db.query_row("SELECT current,generation,format FROM heads WHERE kind=?1 AND key=?2", [key.0, key.1], |r| {
        let digest = r.get(0)?;
        let generation = r.get::<_, i64>(1)?;
        let format = r.get::<_, i64>(2)?;
        Ok((digest, generation, format))
    })
    .optional()
    .map_err(sql)?
    .map_or(
        Ok((None, 0)),
        |(digest, generation, format)| {
            if generation > 0 && format == 1 { Ok((digest, generation)) } else { Err(stale()) }
        },
    )
}

pub(in crate::server::metadata) fn committed(db: &Connection, dir: &witness::ObjectDirectory) -> io::Result<portable_settings::Selection> {
    // 导出只提供已提交的公开投影，待核对的非空回执不能导出为新基线。
    check_receipts(db, [(HOME, None)], false)?;
    let (digest, _) = head(db, HOME)?;
    let digest = digest.ok_or_else(|| invalid("没有已提交的公开首页设置可供备份"))?;
    portable_settings::from_projection(&objects::complete(db, dir, &digest)?)
}

fn verify_head((db, dir): (&Connection, &witness::ObjectDirectory), home: Option<&str>, layout: &Source) -> io::Result<()> {
    if let Some(digest) = home {
        portable_settings::from_projection(&objects::complete(db, dir, digest)?)?;
    }
    // 可信目录对象必须先核验，再与当前实际布局比较。
    let digest = layout.trusted().ok_or_else(stale)?;
    objects::complete(db, dir, digest)?;
    layout.check_backup_layout(db)
}

pub(super) fn authorize(db: &Connection, dir: &witness::ObjectDirectory, source: &Source) -> io::Result<()> {
    // 确认后重新打开索引，不能使用来自另一份索引的可移植设置授权。
    let binding = source.portable().ok_or_else(stale)?;
    if portable_settings::index_id(db)? != binding.destination {
        return Err(stale());
    }
    source.check_head(db, HOME, true)?;
    let layout = state::<Option<Source>>(db, "planLayout")?.flatten().ok_or_else(stale)?;
    verify_head((db, dir), source.trusted(), &layout).map_err(|_| stale())
}

pub(in crate::server::metadata) struct Preview {
    // 只读预览可能有投影而没有确认码，不代表缺失或写入已获准。
    pub current: Option<portable_settings::Selection>,
    pub token: Option<String>,
}

fn candidate(value: &Value) -> Item {
    Item { kind: HOME.0.into(), key: HOME.1.into(), value: value.clone() }
}

fn config_root() -> io::Result<File> {
    // 在选择落盘前共用业务配置读锁，避免颠倒业务与索引的加锁顺序。
    let root = locations::read_config_root()?.ok_or_else(stale)?;
    configuration::try_read_lock(&root)?;
    Ok(root)
}

fn binding(
    (db, dir): (&Connection, &witness::ObjectDirectory),
    root: &File,
    (item, package): (&Item, &str),
) -> io::Result<(Preview, Source, Source)> {
    objects::check_index(db)?;
    let layout_head = head(db, LAYOUT)?;
    let layout = Source::observed(layout_head.0.clone(), None, layout_head);
    let home_head = head(db, HOME)?;
    verify_head((db, dir), home_head.0.as_deref(), &layout)?;
    let (current, witness, original) = configuration::portable_source(root, item)?;
    let changed = current.as_ref() != Some(&item.value);
    let current_hash = receipts::fingerprint(current.as_ref())?;
    let mut source = Source::observed(current_hash, Some(witness), home_head);
    source.bind_portable(Binding { destination: portable_settings::index_id(db)?, original });
    // 确认码只在确实需要改动且目标当前可排队时签发。
    let token = if changed && !pending(db)? && ReadOnly::Config.check(root).is_ok() {
        Some(objects::digest(&serde_json::to_vec(&(package, &source, &layout))?))
    } else {
        None
    };
    let current = current.as_ref().map(portable_settings::from_projection).transpose()?;
    Ok((Preview { current, token }, source, layout))
}

pub(in crate::server::metadata) fn preview(value: &Value, package: &str) -> io::Result<Preview> {
    // 预览不会升级固定库，也不会登记尚未确认的候选。
    let store = Store::existing_cached()?.ok_or_else(stale)?;
    let root = config_root()?;
    let tx = store.db.unchecked_transaction().map_err(sql)?;
    binding((&tx, &store.objects), &root, (&candidate(value), package)).map(|(preview, _, _)| preview)
}

pub(in crate::server::metadata) fn queue(value: &Value, package: &str, token: &str) -> io::Result<()> {
    let store = Store::existing_cached()?.ok_or_else(stale)?;
    let _lease = crate::server::filesystem::locations::storage_session(false)?;
    let root = config_root()?;
    let item = candidate(value);
    let tx = store.db.unchecked_transaction().map_err(sql)?;
    let (preview, source, layout) = binding((&tx, &store.objects), &root, (&item, package))?;
    if preview.token.as_deref() != Some(token) {
        return Err(stale());
    }
    // 结束读取再开可写索引；同一前态还要在新事务里重新授权。
    drop(tx);
    drop(store);
    let mut store = Store::existing()?.ok_or_else(stale)?;
    store.with_objects(|s| {
        let tx = selection::begin(&mut s.db)?;
        // 先记录同一布局绑定再核验该事务中的可信头，不能在登记候选后补核。
        save(&tx, "planLayout", layout)?;
        authorize(&tx, &s.objects, &source)?;
        let target = objects::store_document(&tx, &s.objects, &item.value)?;
        let id = scan::id(HOME.0, HOME.1, SOURCE);
        let step = selection::QueuedStep { id: &id, key: HOME, action: "restore", source: &source, target: Some(&target) };
        selection::insert_step(&tx, 0, step)?;
        save(&tx, "publishing", false)?;
        let committed = tx.commit();
        committed.map_err(sql)
    })
}
