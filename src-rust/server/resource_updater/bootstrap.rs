//! 先验证历史子清单，再持久登记初始化意图。ready 是判断账本丢失的独立依据。

use super::{
    Games,
    bootstrap_receipt::{Candidate, NAMES, Pending, Receipt},
    cache,
    disk::Disk,
    invalid, journal,
    ledger::Ledger,
    manifest::{INDEX, Index, PACKAGE},
    recovery, templates,
};
use crate::server::database::Database;
use rusqlite::{Connection, OptionalExtension};
use std::{io, path::Path};

// 候选字节不属于业务数据库。initializing 是恢复这两份已落盘文件的许可。
pub(super) enum Phase {
    New,
    Installing,
    Ready(bool),
    Missing,
}

// 空表还可能表示用户重建了业务库，这时必须先核对已存在的资源账本。
pub(super) fn phase(db: &Connection) -> io::Result<Phase> {
    let row = db
        .query_row("SELECT phase,seed_games FROM resource_ledger WHERE id=1", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
        .optional()
        .map_err(io::Error::other)?;
    match row {
        None => Ok(Phase::New),
        Some((phase, seed)) if phase == "ready" => Ok(Phase::Ready(seed)),
        Some((phase, false)) if phase == "missing" => Ok(Phase::Missing),
        Some((phase, true)) if phase == "initializing" => Ok(Phase::Installing),
        _ => Err(invalid("资源账本初始化记录损坏")),
    }
}

// 准备释放文件恢复证据之前，业务标志本身必须能经受断电，并且仍处在预期的旧阶段。
fn mark(db: &mut Database, sql: &str) -> io::Result<()> {
    let conn = db.connection().map_err(io::Error::other)?;
    let mode: String = conn.pragma_query_value(None, "journal_mode", crate::server::database::first_column).map_err(io::Error::other)?;
    if !matches!(mode.as_str(), "delete" | "truncate" | "persist" | "wal") {
        return Err(invalid("无法持久登记资源状态：SQLite 未启用持久日志"));
    }
    conn.pragma_update(None, "synchronous", "EXTRA").map_err(io::Error::other)?;
    db.write_transaction(|tx| {
        tx.query_row(sql, [], |_| Ok(()))?;
        Ok(())
    })
    .map_err(io::Error::other)
}

type Loaded = io::Result<Option<(Ledger, Games)>>;

pub(super) fn initialize(disk: &Disk, db: &mut Database, bundle: &Path) -> Loaded {
    load(disk, db, Open::Business(bundle))
}

pub(super) fn resume_existing(disk: &Disk, db: &mut Database) -> Loaded {
    load(disk, db, Open::Recovery)
}

#[derive(Clone, Copy)]
enum Open<'a> {
    Business(&'a Path),
    // 后台只接续已登记的事务，初始化新安装由原启动入口负责。
    Recovery,
}

fn load(disk: &Disk, db: &mut Database, mode: Open<'_>) -> Loaded {
    match phase(db.connection().map_err(io::Error::other)?)? {
        Phase::Missing => recheck(disk, db, mode),
        Phase::Ready(seed) => installed(disk, db, (seed, mode)),
        Phase::New => match mode {
            Open::Business(bundle) => first_open(disk, db, bundle),
            Open::Recovery => Err(invalid("资源账本尚未完成首次初始化")),
        },
        Phase::Installing => {
            recovery::recover(disk, db)?;
            let cache = disk.cache()?;
            let pending = [Candidate::required(&cache, NAMES[0])?, Candidate::required(&cache, NAMES[1])?];
            Ok(Some((finish(disk, db, &pending)?, Games::Seed)))
        }
    }
}

fn first_open(disk: &Disk, db: &mut Database, bundle: &Path) -> Loaded {
    // 没有业务标志就不能回放旧增量意图。
    // 重建库时只接管完整原树，不改写或播种文件。
    recovery::recover(disk, db)?;
    let checked = if let Some(package) = disk.read_bytes(PACKAGE)? {
        Some((load_package(disk, &package)?, Games::Restored))
    } else if let Some(pending) = plan_initialization(disk, db, bundle)? {
        return Ok(Some((finish(disk, db, &pending)?, Games::Seed)));
    } else if disk.is_empty()? {
        // 未附带资源的首次启动走与丢失整树相同的恢复入口，不能写入空账本。
        None
    } else {
        return Err(invalid("活动资源目录非空，但没有总索引或可用的分发资源"));
    };
    mark(db, "INSERT INTO resource_ledger(id,phase,seed_games) VALUES(1,'missing',0) RETURNING id")?;
    Ok(checked)
}

fn installed(disk: &Disk, db: &mut Database, (seed, mode): (bool, Open<'_>)) -> Loaded {
    if !disk.is_empty()? {
        // 正常全树恢复在删除自己的租约之后才提交 ready。两者同时存在须先核对冲突。
        if matches!(mode, Open::Recovery) && cache::occupied(&disk.cache()?, cache::RESTORE)? {
            return Err(invalid("活动资源已登记就绪，但全量恢复租约尚未结清"));
        }
        recovery::recover(disk, db)?;
        let ledger = load_ready(disk)?;
        // 上次可能在 ready 提交后退出。后台留给容量策略盘点，普通业务按原身份结清候选。
        if matches!(mode, Open::Business(_)) {
            Receipt::clear_ready(disk)?;
        }
        return Ok(Some((ledger, if seed { Games::Seed } else { Games::Scan })));
    }
    // 首次确认整根消失只改状态。不能回放或清掉尚待核对的旧发布。
    if matches!(mode, Open::Business(_)) {
        mark(db, "UPDATE resource_ledger SET phase='missing',seed_games=0 WHERE id=1 AND phase='ready' RETURNING id")?;
    }
    Ok(None)
}

// 仅用于已经持久化为 missing 的安装。放回半份目录时仍允许打开桌面；
// 权限和介质错误不是缺内容的证据，不能被吞掉。
pub(super) fn returned<T>(checked: io::Result<T>) -> io::Result<Option<T>> {
    match checked {
        Err(e) if incomplete(&e) => Ok(None),
        result => result.map(Some),
    }
}

fn incomplete(error: &io::Error) -> bool {
    use io::ErrorKind::{InvalidData, NotADirectory, NotFound, UnexpectedEof};
    matches!(error.kind(), InvalidData | NotADirectory | NotFound | UnexpectedEof)
}

fn recheck(disk: &Disk, db: &mut Database, mode: Open<'_>) -> Loaded {
    if disk.is_empty()? {
        return Ok(None);
    }
    // 全树自洽时以它为准。尤其不能向新发布的整树回放遗失前另一套文件的增量日志。
    // 放回的是中断的原树时，仍可依据原有的前后字节、摘要和阶段完成那一次发布。
    let repaired = match load_ready(disk) {
        Err(error) if incomplete(&error) && journal::exists(disk)? => recovery::recover(disk, db).and_then(|()| load_ready(disk)),
        result => result,
    };
    // 常规入口允许降级开启桌面。缓存门禁继续保留失败原因供稍后重试。
    let ready = if matches!(mode, Open::Recovery) { repaired.map(Some) } else { returned(repaired) };
    Ok(ready?.map(|ledger| (ledger, Games::Restored)))
}

pub(super) fn complete_restoration(db: &mut Database) -> io::Result<()> {
    // 调用方已核实整树、同步文件并清理旧意图。失败重开仍按 missing 复核。
    mark(db, "UPDATE resource_ledger SET phase='ready' WHERE id=1 AND phase='missing' RETURNING id")?;
    crate::server::cache_management::settled(crate::server::cache_management::Source::ResourceUpdater);
    Ok(())
}

// 游戏播种与账本首次发布并非同一次调用。只在播种和注册均成功后关闭此权限。
pub(super) fn complete_seeding(db: &mut Database) -> io::Result<()> {
    mark(db, "UPDATE resource_ledger SET seed_games=0 WHERE id=1 AND phase='ready' RETURNING id")
}

pub(super) fn plan_initialization(disk: &Disk, db: &mut Database, bundle: &Path) -> io::Result<Option<Pending>> {
    let Some(bytes) = templates::initial_index(disk, bundle)? else {
        return Ok(None);
    };
    // 安装包里的总索引也经过正式解析，子项集合依照它的内容生成。
    let index = Index::from_bytes(&bytes)?;
    let mut ledger = Ledger::new(index.version);
    let files = match index.files {
        Some(paths) => paths,
        None => {
            let mut paths = disk.manifests()?;
            paths.extend(templates::files(bundle)?);
            paths.sort();
            paths.dedup();
            paths
        }
    };
    for path in files {
        // 旧版允许按需初始化，目录中可能只出现过部分子清单。
        let version = templates::prepare_child(disk, bundle, &path).map_err(|e| io::Error::new(e.kind(), format!("初始化 {path}：{e}")))?;
        // 重试可能看见上次刚改名的子文件，先补做持久化再登记版本。
        disk.sync_published(&path)?;
        ledger.set_version(&path, version)?;
    }
    let package = ledger.to_bytes()?;
    // 两个候选和原始身份均已同步，才允许提交 initializing。
    // 数据库无标志时绝不消费孤立半份候选。
    let cache = disk.cache()?;
    let pending = [Candidate::persist(&cache, NAMES[0], &bytes)?, Candidate::persist(&cache, NAMES[1], &package)?];
    Receipt::record_originals(disk, &pending)?;
    mark(db, "INSERT INTO resource_ledger(id,phase) VALUES(1,'initializing') RETURNING id")?;
    Ok(Some(pending))
}

fn ensure_file(disk: &Disk, path: &str, expected: &[u8]) -> io::Result<()> {
    // 看见预期内容仍要补同步父目录，以覆盖发布后断电的窗口。
    match disk.read_bytes(path)? {
        Some(bytes) if bytes == expected => disk.sync_published(path),
        Some(bytes) if path == INDEX && templates::legacy_index(&bytes) => disk.replace(path, expected),
        None => disk.replace(path, expected),
        Some(_) => Err(invalid(format!("初始化恢复时 {path} 与已登记的内容冲突"))),
    }
}

fn verified(disk: &Disk, index_bytes: &[u8], package: &[u8]) -> io::Result<Ledger> {
    // 持久意图和已发布文件沿用同一套版本、登记与子清单检查。
    let ledger = Ledger::from_bytes(package)?;
    let index = Index::from_bytes(index_bytes)?;
    if ledger.version(INDEX)? != Some(index.version) {
        return Err(invalid("package.toml 与总索引的版本不一致"));
    }
    ledger.covers(index, disk)?;
    ledger.verify_except(disk, INDEX)?;
    Ok(ledger)
}

pub(super) fn publish_initialization(disk: &Disk, db: &mut Database, [index, package]: &Pending) -> io::Result<Ledger> {
    let (index_bytes, package) = (&index.bytes, &package.bytes);
    let ledger = verified(disk, index_bytes, package)?;
    ensure_file(disk, INDEX, index_bytes)?;
    ensure_file(disk, PACKAGE, package)?;
    // 两个名字均已落盘，此后丢失任何一个文件都作为损坏处理。
    mark(db, "UPDATE resource_ledger SET phase='ready' WHERE id=1 AND phase='initializing' RETURNING id")?;
    Ok(ledger)
}

fn finish(disk: &Disk, db: &mut Database, pending: &Pending) -> io::Result<Ledger> {
    let ledger = publish_initialization(disk, db, pending)?;
    let cleanup = clear_finished(disk, pending);
    // 账本已经持久提交。即使同代残留未清理，也可交给缓存策略重新盘点。
    crate::server::cache_management::settled(crate::server::cache_management::Source::ResourceUpdater);
    cleanup.map(|()| ledger)
}

fn clear_finished(disk: &Disk, pending: &Pending) -> io::Result<()> {
    let cache = disk.cache()?;
    let receipt = Receipt::load(&cache);
    match receipt {
        // 原恢复流程亲自读取了旧版的两个文件。仅在本次验证和提交后清理这些句柄。
        Ok(None) => {
            for (candidate, name) in pending.iter().zip(NAMES) {
                candidate.unlink(&cache, name)?;
            }
        }
        Ok(Some(receipt)) => {
            receipt.mark_ready(disk, pending)?;
            Receipt::clear_ready(disk)?;
        }
        // 回执是缓存归属证据，不能使已成功核验的业务资源恢复失败。
        Err(_) => (),
    }
    Ok(())
}

fn load_ready(disk: &Disk) -> io::Result<Ledger> {
    // 只有所有登记条目都通过验证，Store 才交付给业务层。
    let package = disk.read_bytes(PACKAGE)?.ok_or_else(|| invalid("已初始化的 package.toml 缺失"))?;
    load_package(disk, &package)
}

fn load_package(disk: &Disk, package: &[u8]) -> io::Result<Ledger> {
    let index = disk.read_bytes(INDEX)?.ok_or_else(|| invalid("已登记的总索引缺失"))?;
    verified(disk, &index, package)
}
