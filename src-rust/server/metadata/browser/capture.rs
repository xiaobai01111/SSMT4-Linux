//! 收集已有浏览器来源；在线只读最后的观测，不额外打开档案或创建空的 IndexedDB。
//! 数据根决定档案，配置根不会改变 Chromium 权威存储的位置。
//! 报告既包含可信头里已有的角色，也包含本轮严格读出的新增角色。
use super::{
    RECOVERY_ORIGIN, UNAVAILABLE,
    identity::{Endpoint, FILE_ORIGIN, Origin, Profile, has_binding},
    observation, offline,
    payload::Records,
    projection::{Projection, Unavailable, View},
    rebuild, worker,
};
use crate::server::metadata::{Snapshot, fixed::Store, scan::state};
use std::{collections::BTreeSet, io, path::Path};

pub(in crate::server::metadata) fn capture(data: &Path, _: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    let store = Store::existing()?;
    let profile = bound_profile(data, store.as_ref());
    let exclusive = offline::active();
    let catalog = origins(store.as_ref(), profile.as_ref().ok())?;
    let required = store.as_ref().map(|s| state::<String>(&s.db, RECOVERY_ORIGIN)).transpose()?.flatten();
    mark_profile(snapshot, store.as_ref(), (&profile, required.is_some()))?;
    let pending = snapshot.suspect_browser_profile && !exclusive;
    let (unverified, confirmed_empty) = shared_profile((store.as_ref(), data), profile, (&catalog, pending))?;
    let capture =
        Capture { store: store.as_ref(), profile: &unverified, offline: exclusive, required: required.as_deref(), confirmed_empty };
    // 异常的历史地址不能让其他规范来源失去观测。
    for address in catalog {
        if let Ok(origin) = Origin::new(&address) {
            capture.origin(snapshot, &origin)?;
        }
    }
    Ok(())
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
    Ok((Err(io::Error::new(io::ErrorKind::InvalidData, "Chromium 档案须离线核对")), false))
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

fn has_storage(profile: &Profile) -> bool {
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
    confirmed_empty: bool,
}

impl Capture<'_> {
    // 即使档案整个不可达，也要枚举已可信的键以阻止误接受删除。
    fn origin(&self, snapshot: &mut Snapshot, origin: &Origin<'_>) -> io::Result<()> {
        let projection = Projection::new(origin, self.store)?;
        let required = self.required == Some(origin.address);
        let profile = match self.profile {
            Ok(profile) => profile,
            Err(error) => {
                let mut issue = profile_issue(error);
                issue.deferred &= !required;
                projection.unavailable(snapshot, issue);
                return Ok(());
            }
        };
        let endpoint = Endpoint { origin, profile };
        match self.active_records(endpoint)? {
            Ok(records) => projection.project(snapshot, View { identity: &profile.identity, records }),
            Err(reason) => {
                // 已发现差异的来源失联仍须进受限窗口，不能在两种窗口间反复重启。
                projection.unavailable(snapshot, Unavailable { reason, deferred: !required });
                Ok(())
            }
        }
    }

    // 在线与离线只有一个权威读入口，不能用陈旧在线值掩盖离线读取失败。
    fn active_records(&self, endpoint: Endpoint<'_>) -> io::Result<Result<Records, String>> {
        if self.offline {
            return Ok(offline::probe_records(endpoint));
        }
        // 同一现场的离线证书只投影可核对的空值，不能拿未读取的档案补齐空白。
        if self.confirmed_empty {
            endpoint.profile.verify_handoff()?;
            return Ok(Ok(Records::default()));
        }
        let observed = match self.store {
            Some(store) => offline::close_id(|id| observation::load(store, endpoint, id))?,
            None => None,
        };
        Ok(observed.ok_or_else(|| UNAVAILABLE.into()))
    }
}

// 已确认的身份损坏需要可见，权限或暂时访问失败则保留为延迟项。
fn profile_issue(error: &io::Error) -> Unavailable {
    use io::ErrorKind::{InvalidData, NotADirectory, NotFound};
    let reason = if error.kind() == InvalidData { error.to_string() } else { UNAVAILABLE.into() };
    let deferred = !matches!(error.kind(), NotFound | NotADirectory | InvalidData);
    Unavailable { reason, deferred }
}
