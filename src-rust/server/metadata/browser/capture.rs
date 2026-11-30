//! 收集已有浏览器来源；在线只读最后的观测，不额外打开档案或创建空的 IndexedDB。
//! 数据根决定档案，配置根不会改变 Chromium 权威存储的位置。
//! 报告既包含可信头里已有的角色，也包含本轮严格读出的新增角色。
use super::{
    UNAVAILABLE,
    identity::{Endpoint, FILE_ORIGIN, Origin, Profile},
    observation, offline,
    payload::Records,
    projection::{Projection, Unavailable, View},
    worker,
};
use crate::server::metadata::{Snapshot, fixed::Store};
use std::{io, path::Path};

pub(in crate::server::metadata) fn capture(data: &Path, _: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    let store = Store::existing()?;
    let mut catalog = store.as_ref().map(observation::origins).transpose()?.unwrap_or_default();
    let profile = bound_profile(data, store.as_ref());
    if profile.as_ref().is_ok_and(has_static_storage) {
        catalog.insert(FILE_ORIGIN.into());
    }
    let capture = Capture { store: store.as_ref(), profile: &profile, offline: offline::active() };
    for address in catalog {
        capture.origin(snapshot, &Origin::new(&address)?)?;
    }
    Ok(())
}

// 已有绑定需要核对，纯扫描无权把新目录当成正式档案。
fn bound_profile(data: &Path, store: Option<&Store>) -> io::Result<Profile> {
    let profile = Profile::locate(data)?;
    if let Some(store) = store {
        profile.check_binding(data, store)?;
    }
    Ok(profile)
}

// 旧安装还没有来源目录时，仅在存在实际浏览器存储和桌面页面时补查静态来源。
fn has_static_storage(profile: &Profile) -> bool {
    (profile.path.join("IndexedDB").exists() || profile.path.join("Local Storage").exists()) && worker::installed_page()
}

struct Capture<'a> {
    store: Option<&'a Store>,
    profile: &'a io::Result<Profile>,
    offline: bool,
}

impl Capture<'_> {
    // 即使档案整个不可达，也要枚举已可信的键以阻止误接受删除。
    fn origin(&self, snapshot: &mut Snapshot, origin: &Origin<'_>) -> io::Result<()> {
        let projection = Projection::new(origin, self.store)?;
        let profile = match self.profile {
            Ok(profile) => profile,
            Err(error) => {
                projection.unavailable(snapshot, profile_issue(error));
                return Ok(());
            }
        };
        let endpoint = Endpoint { origin, profile };
        match self.active_records(endpoint)? {
            Ok(records) => projection.project(snapshot, View { identity: &profile.identity, records }),
            Err(reason) => {
                projection.unavailable(snapshot, Unavailable { reason, deferred: true });
                Ok(())
            }
        }
    }

    // 在线与离线只有一个权威读入口，不能用陈旧在线值掩盖离线读取失败。
    fn active_records(&self, endpoint: Endpoint<'_>) -> io::Result<Result<Records, String>> {
        if self.offline {
            return Ok(offline::probe_records(endpoint));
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
