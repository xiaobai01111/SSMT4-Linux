//! 只归档正式发布树；还原登记由调用方在业务事务中提交。
//! 原件可能跨卷发布，先在原父目录验证并恢复字节，再在主库恢复登记。
use super::{Item, Snapshot, invalid, plan::ReadOnly};
use crate::server::{
    config::{self, DATABASE_FILE},
    database::{self, Database},
    filesystem::locations::backup_sqlite_snapshot,
    game_install::installed_metadata::recovery as game,
    proton::installation_recovery as component,
};
use rusqlite::Connection;
use serde_json::Value;
use std::{collections::BTreeMap, fs::File, io, os::unix::fs::MetadataExt, path::Path, time::UNIX_EPOCH};

pub(super) fn is_kind(kind: &str) -> bool {
    matches!(kind, component::KIND | game::KIND)
}

// 设备号和 inode 可被同一卷重用，出生时间用来区分同名重建。
pub(crate) fn disk_identity(file: &File) -> io::Result<[u64; 4]> {
    let stat = file.metadata()?;
    let birth = stat.created()?.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    Ok([stat.dev(), stat.ino(), birth.as_secs(), u64::from(birth.subsec_nanos())])
}

pub(super) fn capture_db(data: &Path, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    component::capture(data, db, snapshot)?;
    game::capture(data, db, snapshot)
}

/// 两类登记都只能在调用方持有的业务事务中恢复；没有相应的证据适配器即拒绝写入。
pub(super) fn restore_db(data: &Path, db: &Connection, item: &Item) -> io::Result<()> {
    match item.kind.as_str() {
        component::KIND => component::restore(data, db, item),
        game::KIND => game::restore(data, db, item),
        _ => Err(invalid("不是可恢复的安装登记")),
    }
}

pub(super) fn preflight(data: &Path, item: &Item) -> io::Result<()> {
    match item.kind.as_str() {
        component::KIND => component::preflight(data, item),
        game::KIND => game::preflight(data, item),
        _ => Err(invalid("不是可恢复的安装登记")),
    }
}

pub(super) fn preflight_write(data: &Path, item: &Item) -> io::Result<()> {
    if item.kind == game::KIND {
        game::preflight_write(data, item).map_err(|error| ReadOnly::Target.classify(error))
    } else {
        preflight(data, item)
    }
}

pub(super) fn publish_evidence(data: &Path, item: &Item) -> io::Result<()> {
    // 游戏有可补发的校验原件；组件没有另存正文，发布阶段只能重新核对现有树。
    if item.kind == game::KIND { game::publish(data, item) } else { preflight(data, item) }
}

const GAME_LOCATION: &[&str] = &["binding", "marker", "cache"];

// 比对和写后复查共用同一证据判断；同卷改号不改写可信头，也不授予新的安装归属。
pub(super) fn observed_value<'a>((kind, key): (&str, &str), actual: Option<&'a Value>, trusted: Option<&'a Value>) -> Option<&'a Value> {
    let Some(values) = actual.zip(trusted) else { return actual };
    if values.0 == values.1 {
        return actual;
    }
    // 见证不足时保留实测差异，恢复预检仍可给出具体原因。
    if same_install_site((kind, key), values).unwrap_or(false) { trusted } else { actual }
}

fn same_install_site((kind, key): (&str, &str), values: (&Value, &Value)) -> io::Result<bool> {
    match kind {
        component::KIND => super::roots().and_then(|(data, _)| component::unchanged_after_renumbering(&data, key, values)),
        game::KIND if same_except(values.0, values.1, GAME_LOCATION) => game_same_site(key, values),
        _ => Ok(false),
    }
}

pub(super) fn resumable(data: &Path, item: &Item) -> io::Result<bool> {
    if item.kind != game::KIND {
        return Ok(false);
    }
    game::resumable(data, item)
}

// 换名、重装或替代收据不能通过「接受当前」获得原任务的操作权。
pub(super) fn safe_accept(trusted: Option<&Value>, actual: &Item) -> bool {
    let Some(old) = trusted else { return is_kind(&actual.kind) };
    match actual.kind.as_str() {
        component::KIND => old == &actual.value,
        game::KIND => safe_game_change(old, actual),
        _ => false,
    }
}

fn safe_game_change(old: &Value, actual: &Item) -> bool {
    same_except(old, &actual.value, &["launcher"])
        || (same_except(old, &actual.value, &["launcher", "binding", "marker", "cache"])
            && game_same_site(&actual.key, (&actual.value, old)).unwrap_or(false))
}

fn game_same_site(key: &str, values: (&Value, &Value)) -> io::Result<bool> {
    super::roots().and_then(|(data, _)| game::same_site_after_renumbering(&data, key, values))
}

fn same_except(first: &Value, second: &Value, except: &[&str]) -> bool {
    let (Some(first), Some(second)) = (first.as_object(), second.as_object()) else {
        return false;
    };
    first.iter().filter(|(k, _)| !except.contains(&k.as_str())).eq(second.iter().filter(|(k, _)| !except.contains(&k.as_str())))
}

// 搬迁两端都从只读事务取证，包含已提交但尚未 checkpoint 的 WAL。
// 旧版只升级私有副本，不得在原卷、暂存卷上提前写入迁移历史。
fn installed(data: &Path, config: &File) -> io::Result<Snapshot> {
    let mut snapshot = Snapshot::default();
    if !config::database_file_exists(config, crate::development_resources().is_some())? {
        return Ok(snapshot);
    }
    let database = Database::open_read_only_in(config).map_err(io::Error::other)?;
    let db = database.read_connection().map_err(io::Error::other)?;
    db.execute_batch("BEGIN DEFERRED").map_err(io::Error::other)?;
    collect_installed(data, db, &mut snapshot)?;
    // 位置变更复用已存对象，不为同一字节重新创建恢复代次。
    snapshot.blobs.clear();
    Ok(snapshot)
}

fn collect_installed(data: &Path, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    let version = database::verify_snapshot(db).map_err(io::Error::other)?;
    if version == database::current_version() {
        return capture_db(data, db, snapshot);
    }
    // 新版验证器只接收当前结构；旧版 WAL 和主库合成备份后才能解释登记行。
    let scratch = tempfile::tempdir()?;
    let path = scratch.path().join(DATABASE_FILE);
    backup_sqlite_snapshot(db, &path).map_err(io::Error::other)?;
    let copy = Database::open_at(&path).map_err(io::Error::other)?;
    capture_db(data, copy.read_connection().map_err(io::Error::other)?, snapshot)
}

pub(crate) struct Relocation(Vec<(String, String, String)>);

// 调用方先持布局独占。先在旧布局取证，再改写暂存游戏绑定；
// Metadata 短事务只留下两端摘要，不参与文件树的发布。
pub(crate) fn prepare_relocation(
    old: (&Path, &File),
    staged: (&Path, &File),
    rebind_games: impl FnOnce() -> io::Result<()>,
) -> io::Result<Relocation> {
    if !super::initialized()? {
        rebind_games()?;
        return Ok(Relocation(Vec::new()));
    }
    let before = installed(old.0, old.1)?;
    rebind_games()?;
    let after = installed(staged.0, staged.1)?;
    // 按稳定键对齐原、目标两侧，不能按目录枚举次序给游戏互换所有权。
    let replacements = by_key(&after);
    let mut changes = Vec::new();
    for item in before.items {
        if let Some(change) = prepare_binding(item, &replacements)? {
            changes.push(change);
        }
    }
    Ok(Relocation(changes))
}

fn by_key(snapshot: &Snapshot) -> BTreeMap<(&str, &str), &Value> {
    snapshot.items.iter().map(|i| ((i.kind.as_str(), i.key.as_str()), &i.value)).collect()
}

// 不认可仅在暂存卷出现的登记，也不把内容变化归为位置迁移。
fn prepare_binding(
    Item { kind, key, value }: Item,
    replacements: &BTreeMap<(&str, &str), &Value>,
) -> io::Result<Option<(String, String, String)>> {
    let target = replacements.get(&(kind.as_str(), key.as_str())).ok_or_else(|| invalid("搬迁未保有原安装证据"))?;
    if !relocated_value(&kind, &value, target) {
        return Err(invalid("搬迁只能更新已验证安装的位置身份"));
    }
    let change = super::prepare_change((&kind, &key), Some(&value), Some(target))?;
    Ok(change.map(|id| (kind, key, id)))
}

// 外部游戏缓存与组件树的可迁移身份字段不同；其余所有已签名的逻辑值均须相同。
fn relocated_value(kind: &str, original: &Value, target: &Value) -> bool {
    let location = if kind == game::KIND { &["binding", "marker", "cache"][..] } else { &["tree", "marker"][..] };
    same_except(original, target, location)
}

// 发布后先确认所有新绑定可回读；缺任一项都不能逐项完成准备记录。
pub(crate) fn finish_relocation(active: (&Path, &File), changes: Relocation) -> io::Result<()> {
    if changes.0.is_empty() {
        return Ok(());
    }
    let actual = installed(active.0, active.1).map_err(super::unprotected)?;
    let items = by_key(&actual);
    if !changes.0.iter().all(|(kind, key, _)| items.contains_key(&(kind.as_str(), key.as_str()))) {
        return Err(super::unprotected(invalid("新布局未保有原安装证据")));
    }
    changes.0.into_iter().try_for_each(|(kind, key, id)| {
        let value = items.get(&(kind.as_str(), key.as_str())).copied();
        super::finish(Some(id), value)
    })
}
