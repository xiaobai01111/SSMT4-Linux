//! 从可信头逐项选择 Chromium 数据；旧观测与整档案备份只用于核对原件。
mod directory;
mod inventory;
pub(super) mod probe;
mod publication;
pub(super) mod reset;
#[cfg(test)]
mod tests;

use super::{
    identity::{Endpoint, Origin, PROFILE_DIR, Profile, ProfileBinding, binding_key},
    migration, offline, payload,
    restore::Mode,
    worker,
};
use crate::server::filesystem::volume;
use crate::server::metadata::{
    fixed::Store,
    invalid, objects,
    rebuild_receipt::{Item as ReceiptItem, Kind as ReceiptKind, Outcome},
    roots,
    scan::{save, state},
    sql,
};
use directory::{Original, Root};
use inventory::{Inventory, Manifest, Targets, Values};
use publication::{COMPENSATION_BLOCKER, Confirmed, is_compensation_issue, staged};
pub(in crate::server::metadata) use publication::{compensation_issue, compensation_root};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs::File, io, os::unix::fs::MetadataExt, path::Path};

// 计划只钉住宿主算出的指纹，不能携带 IPC 提供的目标或恢复值。
pub(in crate::server::metadata) const PROFILE_PLAN: &str = "browserProfilePlan";
const RESET_EVIDENCE: &str = "browserProfileResetEvidence";
const HELD: &str = "browserProfileHeld";
pub(in crate::server::metadata) const HELD_REASON: &str = "本次未选中，可信副本仍保留";
const RESET_UNVERIFIED: &str = "无法确认 Chromium 档案已清空；不会覆盖原件";
const PATH_BLOCKED: &str = "无法核对原 Chromium 档案与活动数据根";
const READBACK_FAILED: &str = "Chromium 档案回读与确认的备份不一致";

#[derive(Serialize)]
pub(in crate::server::metadata) struct ProfileItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    origin: Option<String>,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip)]
    needs_configuration: bool,
}

/// 界面只收到这一份投影，来源摘要、备份值及目录身份都不在序列化结果内。
#[derive(Serialize)]
pub(in crate::server::metadata) struct ProfilePreview {
    pub items: Vec<ProfileItem>,
    pub blocker: Option<String>,
    #[serde(skip)]
    pub fingerprint: String,
    #[serde(skip)]
    manifest: String,
    #[serde(skip)]
    original: Option<Original>,
}
// 缺少根见证时报告原因，不公布任何可确认的项目。

impl ProfilePreview {
    fn blocked(reason: &str) -> Self {
        Self {
            items: Vec::new(),
            blocker: Some(reason.into()),
            fingerprint: objects::digest(reason.as_bytes()),
            manifest: String::new(),
            original: None,
        }
    }

    pub fn confirm(&self, items: Vec<String>) -> io::Result<ProfilePlan> {
        self.validate_selection(&items)?;
        Ok(ProfilePlan { fingerprint: self.fingerprint.clone(), manifest: self.manifest.clone(), original: self.original.clone(), items })
    }

    fn validate_selection(&self, items: &[String]) -> io::Result<()> {
        let selected = items.iter().map(String::as_str).collect::<BTreeSet<_>>();
        let available = self.items.iter().filter_map(|item| item.id.as_deref()).collect::<BTreeSet<_>>();
        if selected.is_empty() || selected.len() != items.len() || !selected.is_subset(&available) {
            return Err(invalid("请选择不重复的可恢复 Chromium 项目"));
        }
        Ok(())
    }

    // 独立进程已严格回读同一批目标，才把通过核验的选择对应到确认清单。
    fn receipt_after_readback(&self, items: &[String]) -> io::Result<Vec<ReceiptItem>> {
        let selected = items.iter().map(String::as_str).collect::<BTreeSet<_>>();
        self.items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let outcome = match item.id.as_deref() {
                    Some(id) if selected.contains(id) => Outcome::Verified,
                    Some(_) => Outcome::NotSelected,
                    None if item.needs_configuration => Outcome::NeedsConfiguration,
                    None => Outcome::Unavailable,
                };
                Ok(ReceiptItem { number: index + 1, kind: ReceiptKind::from((item.kind, ""))?, outcome })
            })
            .collect()
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(in crate::server::metadata) struct ProfilePlan {
    fingerprint: String,
    manifest: String,
    original: Option<Original>,
    items: Vec<String>,
}

// 未选中的头按新档案身份保留，避免另一块卷上的相似目录继承说明和使用权限。
pub(super) fn held(db: &Connection, profile: &Profile) -> io::Result<Vec<(String, String, i64)>> {
    Ok(state(db, &held_key(&profile.identity))?.unwrap_or_default())
}

fn held_key(identity: &str) -> String {
    format!("{HELD}:{identity}")
}

// 无遗留头时移除记录，与新档案未跳过任何项目的状态一致。
pub(super) fn save_held(db: &Connection, identity: &str, heads: &[(String, String, i64)]) -> io::Result<()> {
    if heads.is_empty() {
        db.execute("DELETE FROM state WHERE name=?", [held_key(identity)]).map_err(sql)?;
        return Ok(());
    }
    save(db, &held_key(identity), heads)
}

pub(super) fn release_held(db: &Connection, profile: &Profile, (kind, key): (&str, &str)) -> io::Result<()> {
    let mut heads = held(db, profile)?;
    let len = heads.len();
    heads.retain(|(k, id, _)| k != kind || id != key);
    if len != heads.len() {
        profile.verify_handoff()?;
        save_held(db, &profile.identity, &heads)?;
    }
    Ok(())
}

// 两个目录必须来自已授权的复制事务，不可借此发现同名活动目录。
/// 只在显式布局迁移核对完目标副本后登记，不给同名活动档案补签绑定。
pub(crate) fn relocate_browser_profile(old: (&Path, &File), new: (&Path, &File)) -> io::Result<()> {
    let Some(mut store) = Store::existing()? else { return Ok(()) };
    let Some(expected) = ProfileBinding::load(old.1, &store.db, &store.objects)?.expected else { return Ok(()) };
    let previous = Profile::active(old.0, old.1)?;
    if expected != previous.identity || state::<serde_json::Value>(&store.db, PROFILE_PLAN)?.is_some() {
        return Err(stale());
    }
    let key = binding_key(&volume::identify(new.1)?, new.1.metadata()?.ino());
    let copied = Profile::active(new.0, new.1)?;
    let heads = held(&store.db, &previous)?;
    let tx = store.db.transaction().map_err(sql)?;
    save(&tx, &key, &copied.identity)?;
    save_held(&tx, &copied.identity, &heads)?;
    let committed = tx.commit();
    committed.map_err(sql)
}

// 已确认保留的缺值不能把部分恢复的档案误判为完整重置。
pub(super) fn has_lost_values(db: &Connection, profile: &Profile, address: Option<&str>) -> io::Result<bool> {
    let held = held(db, profile)?;
    Manifest::load(db)?.has_lost(address, &held)
}

// 缺键与无法读取的键不同，凭据标记也不能当作验明为空。
pub(super) fn empty_records(records: &payload::Records) -> bool {
    records.records.is_empty() && records.unreadable.is_empty() && records.credentials.is_empty()
}

fn active_root(store: &Store) -> io::Result<Root> {
    let path = if migration::configured(&store.db)? { migration::root()? } else { roots()?.0 };
    Root::open_owned(path)
}

// 非独占窗口只可复用与当前文件完全一致的离线证据。
pub(in crate::server::metadata) fn preview_profile(store: &Store) -> io::Result<Option<ProfilePreview>> {
    let inspected = active_root(store).and_then(|root| {
        let Some(old) = root.binding(&store.db, &store.objects)? else { return Ok(None) };
        inspect_profile(store, &root, &old)
    });
    match inspected {
        Ok(inventory) => Ok(inventory.map(|inventory| inventory.preview)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) if is_compensation_issue(&error) => Ok(Some(ProfilePreview::blocked(COMPENSATION_BLOCKER))),
        Err(error) => Ok(Some(ProfilePreview::blocked(&format!("{PATH_BLOCKED}（{}）", error.kind())))),
    }
}

fn inspect_profile(store: &Store, root: &Root, old: &str) -> io::Result<Option<Inventory>> {
    let original = root.original(PROFILE_DIR)?;
    let assessment = reset::assess(store, root, (old, original.as_ref()))?;
    if assessment == reset::Assessment::ExistingValues {
        return Ok(None);
    }
    // 只有证实为空或可解释的读错才需要打开可信备份目录。
    let mut inventory = Inventory::load(store, (root, old), original.clone())?;
    root.attached()?;
    // 耗时的对象检查后再核对活动名称，旧读数不得转移到替换目录。
    if root.original(PROFILE_DIR)? != original {
        return Err(stale());
    }
    match (assessment, original) {
        // 显式检查只持久化展示报告；队列确认会重新读取，不需要在这里写入空档案见证。
        (reset::Assessment::ProbedEmpty(origins), Some(original)) if !offline::checking_archive() => {
            reset::remember(store, (root, original), origins)?;
        }
        (reset::Assessment::Unverified, _) => inventory.preview.blocker = Some(RESET_UNVERIFIED.into()),
        _ => (),
    }
    Ok(Some(inventory))
}

/// 套件启动时才可执行；在线确认不触碰 Chromium 或暂存目录。
pub(in crate::server::metadata) fn apply_profile(store: &mut Store, plan: &ProfilePlan) -> io::Result<()> {
    let resume = staged(&store.db)?;
    if !offline::active() {
        return Err(invalid("必须在独占维护时重建 Chromium 档案"));
    }
    let root = active_root(store)?;
    let old = root.binding(&store.db, &store.objects)?.ok_or_else(|| invalid(PATH_BLOCKED))?;
    // 续作允许活动目录已改名，仍须出示原始确认和随后登记的发布见证。
    let inventory = if resume {
        Inventory::load(store, (&root, &old), plan.original.clone())?
    } else {
        inspect_profile(store, &root, &old)?.ok_or_else(stale)?
    };
    let preview = &inventory.preview;
    // 即使续作已经改名，仍用原来的目录与对象目录指纹核对同一份选择。
    if preview.blocker.is_some()
        || preview.fingerprint != plan.fingerprint
        || preview.manifest != plan.manifest
        || preview.original != plan.original
    {
        return Err(stale());
    }
    // 逐项 ID 也要复核，不能依靠步骤数组长度来推断执行授权。
    preview.validate_selection(&plan.items)?;
    let (targets, held, preview) = inventory.select(&plan.items);
    Confirmed::new(&root, &old, plan).apply(store, (&targets, &preview), held)
}

// 复用常规过期提示，但不复用逐项接受、删除或还原的授权。
fn stale() -> io::Error {
    io::Error::other(crate::UiIssue::new("METADATA_REPORT_STALE", "Chromium 重建的原档案或备份已改变，请重新校验"))
}

// 预检逐来源证明新档案为空，写入仍要求相同的空前态，且不合并其他来源。
fn stage_targets(profile: &Profile, targets: &Targets) -> io::Result<()> {
    for (address, values) in targets {
        let origin = Origin::new(address)?;
        let endpoint = Endpoint { origin: &origin, profile };
        for (role, value) in values {
            let actual = Mode::Preflight.change(endpoint, role, (None, Some(value)))?;
            verify_records(&actual, None)?;
        }
        for (role, value) in values {
            Mode::Apply.change(endpoint, role, (None, Some(value)))?;
        }
    }
    Ok(())
}

// 这一路径只验证启动器拥有的记录，不承诺 Chromium 档案的其他全局状态。
fn verify_records(actual: &payload::Records, expected: Option<&Values>) -> io::Result<()> {
    // 完整严格读数不允许多出的记录或不可读角色；逐项写入成功不是发布证明。
    let equal = expected.map_or_else(|| actual.records.is_empty(), |values| actual.records == *values);
    if actual.unreadable.is_empty() && actual.credentials.is_empty() && equal { Ok(()) } else { Err(invalid(READBACK_FAILED)) }
}

// 每次严格回读都启动新的维护进程，跨过 Electron 会话与写事务的生命周期。
fn verify_targets(profile: &Profile, targets: &Targets, installed: bool) -> io::Result<()> {
    for (address, values) in targets {
        let origin = Origin::new(address)?;
        let endpoint = Endpoint { origin: &origin, profile };
        let actual = worker::run(endpoint, None)?;
        verify_records(&actual, Some(values))?;
        if installed {
            // 本轮后续比较只能看已独立复核的活动目录，不能继承写进程或旧档案的缓存。
            offline::replace(endpoint, actual)?;
        }
    }
    Ok(())
}
