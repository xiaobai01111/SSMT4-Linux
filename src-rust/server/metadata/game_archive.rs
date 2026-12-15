//! 修复恢复库中的副本，不还原登记、不修改游戏，也不从游戏目录重新生成内容。
use super::{Snapshot, business_db, fixed::Store, installs, invalid, objects, plan, receipts, required_store, roots, scan, session, sql};
use crate::{
    UiIssue,
    server::{
        filesystem::locations,
        game_install::{guard, installed_metadata::recovery as game, manifest},
    },
};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::{collections::BTreeMap, io};

// 绑定保存在内部报告里，客户端只得到该项是否可维修。
pub(super) const BINDINGS: &str = "gameEvidenceBindings";

// 绑定格式包含此元组的完整顺序，包括可信头当时的代次。
type Target<'a> = (&'a str, &'a str, &'a str, i64);

pub(super) struct Checked {
    binding: Option<String>,
    faults: BTreeMap<String, objects::repair::Fault>,
}

impl Checked {
    pub(super) fn binding(self) -> Option<String> {
        self.binding
    }
}

// 先独立验证可信头的 JSON、当前登记的原件及两者的一致性，再检查头指向的子件。
pub(super) fn checked(store: &Store, snapshot: &Snapshot, (target, actual): (Target<'_>, &Value)) -> io::Result<Checked> {
    let (kind, key, head, _) = target;
    if kind != game::KIND || !snapshot.game_archive_ready.contains(key) {
        return Err(invalid("没有可用于维修的原安装证据"));
    }
    let trusted = objects::value(&store.db, &store.objects, head)?;
    if installs::observed_value((kind, key), Some(actual), Some(&trusted)) != Some(&trusted) {
        return Err(invalid("活动登记与可信恢复记录不符"));
    }
    let faults = linked_faults(store, snapshot, (head, &trusted))?;
    // 无故障就不签发维修绑定；故障见证还须绑定主库与活动布局。
    let binding = if faults.is_empty() {
        None
    } else {
        let layout = receipts::head(&store.db, "layout", "active")?;
        let database = (snapshot.database_file, snapshot.database_birth);
        let material = serde_json::to_vec(&(target, layout, database, actual, &faults))?;
        Some(objects::digest(&material))
    };
    Ok(Checked { binding, faults })
}

fn linked_faults(
    store: &Store,
    snapshot: &Snapshot,
    (head, trusted): (&str, &Value),
) -> io::Result<BTreeMap<String, objects::repair::Fault>> {
    let mut ids = Vec::new();
    objects::references(trusted, &mut ids)?;
    let mut faults = BTreeMap::new();
    for id in ids {
        let linked: bool =
            store.db.query_row("SELECT EXISTS(SELECT 1 FROM links WHERE parent=? AND child=?)", [head, id], |r| r.get(0)).map_err(sql)?;
        // 可信头只能授权自己的子件，恢复字节则必须来自本轮已核验的安装原件。
        if !linked || !snapshot.blobs.contains_key(id) {
            return Err(invalid("原件没有可信引用或未从活动安装验证"));
        }
        if let Some(fault) = objects::repair::inspect(store, id)? {
            faults.insert(id.to_owned(), fault);
        }
    }
    Ok(faults)
}

fn issue(code: &'static str, message: &'static str) -> io::Error {
    io::Error::other(UiIssue::new(code, message))
}

fn busy() -> io::Error {
    issue("METADATA_GAME_EVIDENCE_BUSY", "游戏或恢复计划正在使用原证据，请完成当前操作后重新校验")
}

#[derive(Default)]
struct Progress {
    started: bool,
    completed: usize,
}

impl Progress {
    // 任何对象已经进入发布时，不再把后续故障告知用户为「未开始」。
    fn classify(&self, error: io::Error) -> io::Error {
        if self.started {
            let issue = UiIssue::new("METADATA_GAME_EVIDENCE_PARTIAL", "恢复副本尚未全部确认，请重新校验后继续维修");
            return io::Error::other(issue.param("completed", self.completed.to_string()));
        }
        if error.kind() == io::ErrorKind::WouldBlock {
            return busy();
        }
        if UiIssue::from_io(&error).is_some() {
            return error;
        }
        log::debug!("未能维修游戏恢复副本：{}", error.kind());
        issue("METADATA_GAME_EVIDENCE_UNAVAILABLE", "无法证实或写入游戏恢复副本，原安装未修改")
    }

    fn publish(&mut self, store: &mut Store, mut active: Snapshot, confirmed: Confirmation<'_>) -> io::Result<()> {
        let Confirmation { key, head, generation, binding } = confirmed;
        let row = active.items.iter().find(|item| item.kind == game::KIND && item.key == key).ok_or_else(plan::stale)?;
        let target = (game::KIND, key, head.as_str(), generation);
        // 检查与发布之间可能换盘或损坏方式改变，必须复算用户看过的绑定。
        let checked = checked(store, &active, (target, &row.value)).map_err(|_| plan::stale())?;
        if checked.binding.as_deref() != Some(binding.as_str()) {
            return Err(plan::stale());
        }
        for (id, fault) in checked.faults {
            let file = active.blobs.remove(&id).ok_or_else(plan::stale)?;
            // 每次发布前都核对布局；部分完成的对象不会解锁后续对象的授权。
            locations::check_observed_roots()?;
            objects::repair::publish(store, (&id, fault, file), &mut self.started)?;
            self.completed += 1;
        }
        // 整个头及其子件可从恢复库回读才算对象维修结束。
        objects::document(store, &head).map(drop)
    }
}

// 任务号必须与报告键中的十进制形式一致，避免用别名取得安装锁。
pub(super) fn target_key(key: &str) -> io::Result<(&str, i64)> {
    let (game, job) = key.split_once('/').ok_or_else(plan::stale)?;
    let id = job.parse::<i64>().map_err(|_| plan::stale())?;
    if !manifest::valid_id(game) || id <= 0 || id.to_string() != job {
        return Err(plan::stale());
    }
    Ok((game, id))
}

// 路径存在不代表活动布局仍可信；维修不能接受正在迁移的布局。
fn authoritative_layout(store: &Store) -> io::Result<()> {
    locations::check_observed_roots()?;
    let digest = receipts::head(&store.db, "layout", "active")?.ok_or_else(plan::stale)?;
    let saved = objects::document(store, &digest)?;
    if locations::capture_active()?.as_ref() != Some(&saved) {
        return Err(plan::stale());
    }
    Ok(())
}

struct Confirmation<'a> {
    key: &'a str,
    head: String,
    generation: i64,
    binding: String,
}

fn confirmed<'a>(store: &Store, (key, report_id): (&'a str, &str)) -> io::Result<Confirmation<'a>> {
    // 使用页面实际看过的缓存，以后只重验该项，不另开浏览器或重用不相关的浏览器见证。
    let report = scan::state::<Value>(&store.db, "report")?.ok_or_else(plan::stale)?;
    if report["reportId"].as_str() != Some(report_id) {
        return Err(plan::stale());
    }
    let binding = report[BINDINGS][key].as_str().ok_or_else(plan::stale)?;
    // 正在结算的游戏和布局都可能改变证据；普通恢复计划也独占发布权。
    let unsettled = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM receipts WHERE (kind=?1 AND key=?2) OR (kind='layout' AND key='active'))",
            (game::KIND, key),
            |r| r.get::<_, bool>(0),
        )
        .map_err(sql)?;
    if unsettled || plan::pending(&store.db)? {
        return Err(busy());
    }
    // 旧版、墓碑和未经确认的头都不能证明子对象归属。
    let head = store
        .db
        .query_row(
            "SELECT current,generation FROM heads WHERE kind=?1 AND key=?2 AND current IS NOT NULL AND format=1 AND generation>0",
            (game::KIND, key),
            |r| r.try_into(),
        )
        .optional()
        .map_err(sql)?;
    let (head, generation) = head.ok_or_else(plan::stale)?;
    Ok(Confirmation { key, head, generation, binding: binding.to_owned() })
}

fn run_locked(key: &str, report_id: &str, progress: &mut Progress) -> io::Result<Value> {
    let target = target_key(key)?;
    let _layout = locations::storage_session(false)?;
    locations::check_observed_roots()?;
    // 与游戏写者用相同锁序；没用过的任务不创建新的锁文件或游戏目录。
    let game_lock = guard::lookup(target.0)?;
    game_lock.as_ref().map(guard::exclusive).transpose()?;
    let mut store = required_store()?;
    objects::check_index(&store.db)?;
    // 先检查用户选择，避免为过期报告打开业务库或锁住对象目录。
    confirmed(&store, (key, report_id))?;
    authoritative_layout(&store)?;
    let (data, config) = roots()?;
    let root = locations::read_config_root()?.ok_or_else(plan::stale)?;
    business_db::with_game_archive((&data, &config, &root), target, |active| {
        store.with_objects(|store| {
            let confirmed = confirmed(store, (key, report_id))?;
            authoritative_layout(store)?;
            // 锁文件可能在第一次查找之后新建；那时不能沿用「未被写者使用」的判断。
            if game_lock.is_none() && guard::lookup(target.0)?.is_some() {
                return Err(busy());
            }
            progress.publish(store, active, confirmed)
        })
    })?;
    drop(game_lock);
    refresh_report(&mut store, key)
}

fn refresh_report(store: &mut Store, key: &str) -> io::Result<Value> {
    // 注册表与恢复副本都回读后才刷新普通检查结果；浏览器仍只用已存在的读数。
    let mut snapshot = scan::capture_with_browser(true)?;
    snapshot.deferred.append(&mut snapshot.contended);
    let report = scan::build(store, snapshot)?;
    // 必须看到可信行已一致，备用候选的成功不能当作正式维修完成。
    if !report.rows.iter().any(|row| row.kind == game::KIND && row.key == key && row.source == "trusted" && row.state == "consistent") {
        return Err(invalid("游戏恢复副本未通过最终回读"));
    }
    session::publish(store, &report)
}

pub(super) fn run(key: &str, report_id: &str) -> io::Result<Value> {
    let mut progress = Progress::default();
    run_locked(key, report_id, &mut progress).map_err(|error| progress.classify(error))
}
