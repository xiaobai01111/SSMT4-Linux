//! 收集已有浏览器来源；在线只读最后的观测，不额外打开档案或创建空的 IndexedDB。
//! 数据根决定档案，配置根不会改变 Chromium 权威存储的位置。
//! 报告既包含可信头里已有的角色，也包含本轮严格读出的新增角色。
use super::{
    OFFLINE_REQUIRED, RECOVERY_ORIGIN, SOURCE_RECHECK, UNOBSERVED,
    identity::{Endpoint, FILE_ORIGIN, Origin, Profile, has_binding},
    observation::{self, SourceUpdate},
    offline,
    payload::Records,
    projection::{Projection, Unavailable, View},
    rebuild, worker,
};
use crate::server::metadata::{Snapshot, fixed::Store, scan::state};
use std::{collections::BTreeSet, io, path::Path};

const READ_FAILED: &str = "无法读取原 Chromium 档案或本轮观测";

pub(in crate::server::metadata) fn capture(data: &Path, _: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    let store = Store::existing()?;
    let profile = bound_profile(data, store.as_ref());
    let exclusive = offline::active();
    let catalog = origins(store.as_ref(), profile.as_ref().ok())?;
    let required = store.as_ref().map(|s| state::<String>(&s.db, RECOVERY_ORIGIN)).transpose()?.flatten();
    let rechecks = store.as_ref().map(|s| observation::rechecks(&s.db)).transpose()?.unwrap_or_default();
    mark_profile(snapshot, store.as_ref(), (&profile, required.is_some()))?;
    let pending = snapshot.suspect_browser_profile && !exclusive;
    let (unverified, confirmed_empty) = shared_profile((store.as_ref(), data), profile, (&catalog, pending))?;
    let capture = Capture {
        store: store.as_ref(),
        profile: &unverified,
        offline: exclusive,
        required: required.as_deref(),
        rechecks: &rechecks,
        confirmed_empty,
    };
    // 异常的历史地址不能让其他规范来源失去观测。
    for origin in catalog.iter().filter_map(|address| Origin::new(address).ok()) {
        capture.origin(snapshot, &origin)?;
    }
    Ok(())
}

// 用真实现场替换目标来源的采集分区，不借用其他来源、不绕过布局或档案错误。
pub(super) fn replace_source(snapshot: &mut Snapshot, store: &Store, source: &SourceUpdate<'_>) -> io::Result<()> {
    let Endpoint { origin, profile } = source.live.endpoint;
    if snapshot.suspect_browser_profile
        || snapshot.issues.iter().any(|(kind, key, _)| kind == "layout" || (kind == "browser" && key == "*"))
    {
        return Err(super::unavailable());
    }
    clear_source(snapshot, origin);
    let projection = Projection::new(origin, Some(store))?;
    if let Some(records) = &source.records {
        projection.project(snapshot, View { identity: &profile.identity, records: records.clone() })
    } else {
        projection.unavailable(snapshot, Unavailable { reason: OFFLINE_REQUIRED.into(), deferred: false });
        Ok(())
    }
}

// 只清掉将由同一来源重投影的部分，其他来源及全局错误不受影响。
fn clear_source(snapshot: &mut Snapshot, origin: &Origin<'_>) {
    let owns = |kind: &str, key: &str| origin.owns(kind, key) || (kind == "browser" && key == origin.digest);
    snapshot.items.retain(|item| !owns(&item.kind, &item.key));
    snapshot.witnesses.retain(|(kind, key), _| !owns(kind, key));
    snapshot.issues.retain(|(kind, key, _)| !owns(kind, key));
    snapshot.deferred.retain(|(kind, key)| !owns(kind, key));
}

// 新安装或补查时可能出现静态来源；空值证书必须覆盖实际检查的同一组来源。
pub(super) fn origins(store: Option<&Store>, profile: Option<&Profile>) -> io::Result<BTreeSet<String>> {
    let mut catalog = store.map(|s| observation::origins(&s.db)).transpose()?.unwrap_or_default();
    if profile.is_some_and(has_static_storage) {
        catalog.insert(FILE_ORIGIN.into());
    }
    Ok(catalog)
}

// 共享只缺读数，不会抹去已经核实的缺失或目录代次变化。
fn shared_profile(
    (store, data): (Option<&Store>, &Path),
    profile: io::Result<Profile>,
    (catalog, pending): (&BTreeSet<String>, bool),
) -> io::Result<(io::Result<Profile>, bool)> {
    let (Some(store), Ok(current), true) = (store, &profile, pending) else { return Ok((profile, false)) };
    if rebuild::reset::shared_empty(store, (data, current), catalog)? {
        return Ok((profile, true));
    }
    Ok((Err(io::Error::new(io::ErrorKind::InvalidData, OFFLINE_REQUIRED)), false))
}

// 共享扫描仅在身份或物理存储异常时要求离线复核，不能从旧观测推断重置。
fn mark_profile(snapshot: &mut Snapshot, store: Option<&Store>, (profile, required): (&io::Result<Profile>, bool)) -> io::Result<()> {
    let Some(store) = store else { return Ok(()) };
    let Ok(profile) = profile else {
        snapshot.suspect_browser_profile = has_binding(&store.db)?;
        return Ok(());
    };
    snapshot.held_browser_heads = rebuild::held(&store.db, profile)?;
    let needs_probe = offline::active() || required || !has_storage(profile);
    snapshot.suspect_browser_profile = needs_probe && rebuild::has_lost_values(&store.db, profile, None)?;
    Ok(())
}

pub(super) fn has_storage(profile: &Profile) -> bool {
    let held = profile.held_path();
    rebuild::probe::STORAGE.iter().any(|name| held.join(name).exists())
}

// 已有绑定需要核对，纯扫描无权把新目录当成正式档案。
fn bound_profile(data: &Path, store: Option<&Store>) -> io::Result<Profile> {
    let profile = Profile::locate(data)?;
    if let Some(store) = store {
        profile.check_binding(store)?;
    }
    Ok(profile)
}

// 旧安装还没有来源目录时，仅在存在实际浏览器存储和桌面页面时补查静态来源。
fn has_static_storage(profile: &Profile) -> bool {
    has_storage(profile) && worker::installed_page()
}

struct Capture<'a> {
    store: Option<&'a Store>,
    profile: &'a io::Result<Profile>,
    offline: bool,
    required: Option<&'a str>,
    rechecks: &'a BTreeSet<String>,
    confirmed_empty: bool,
}

impl Capture<'_> {
    // 即使档案整个不可达，也要枚举已可信的键以阻止误接受删除。
    fn origin(&self, snapshot: &mut Snapshot, origin: &Origin<'_>) -> io::Result<()> {
        let projection = Projection::new(origin, self.store)?;
        let mut issue = match self.view(origin) {
            Ok(view) => return projection.project(snapshot, view),
            Err(issue) => issue,
        };
        // 已登记待复核的来源不能以普通缺测推迟。
        issue.deferred &= self.required != Some(origin.address);
        projection.unavailable(snapshot, issue);
        Ok(())
    }

    fn view(&self, origin: &Origin<'_>) -> Result<View<'_>, Unavailable> {
        let profile = self.profile.as_ref().map_err(profile_issue)?;
        let endpoint = Endpoint { origin, profile };
        match self.active_records(endpoint) {
            Ok(Some(records)) => Ok(View { identity: &profile.identity, records }),
            Ok(None) => Err(self.no_observation(origin)),
            // 专用档案检查失败后仍提示离线核对，不能展示在线读数。
            Err(_) if offline::checking_archive() => Err(Unavailable { reason: OFFLINE_REQUIRED.into(), deferred: true }),
            Err(reason) => Err(Unavailable { reason, deferred: true }),
        }
    }

    fn no_observation(&self, origin: &Origin<'_>) -> Unavailable {
        let reason = if self.required == Some(origin.address) {
            OFFLINE_REQUIRED
        } else if self.rechecks.contains(origin.address) {
            SOURCE_RECHECK
        } else {
            UNOBSERVED
        };
        Unavailable { reason: reason.into(), deferred: true }
    }

    // 没有本轮观测与已有观测损坏是不同的事件；离线也不回退到旧观测。
    fn active_records(&self, endpoint: Endpoint<'_>) -> Result<Option<Records>, String> {
        if self.offline {
            return offline::probe_records(endpoint, |records| Some(records.clone()));
        }
        // 同一现场的离线证书只投影可核对的空值，不能拿未读取的档案补齐空白。
        if self.confirmed_empty {
            endpoint.profile.verify_handoff().map_err(|_| READ_FAILED.to_owned())?;
            return Ok(Some(Records::default()));
        }
        let Some(store) = self.store else { return Ok(None) };
        offline::close_id(|id| observation::load(store, endpoint, id)).map_err(|_| READ_FAILED.into())
    }
}

// 已确认的身份损坏需要可见，权限或暂时访问失败则保留为延迟项。
fn profile_issue(error: &io::Error) -> Unavailable {
    use io::ErrorKind::{InvalidData, NotADirectory, NotFound};
    let reason = if error.kind() == InvalidData { error.to_string() } else { READ_FAILED.into() };
    let deferred = !matches!(error.kind(), NotFound | NotADirectory | InvalidData);
    Unavailable { reason, deferred }
}
