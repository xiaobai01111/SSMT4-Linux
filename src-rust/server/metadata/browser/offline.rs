//! 仅持有布局独占租约的一轮维护可以访问原 Chromium 档案。
//! 正常模式仍以在线页面为权威；此处缓存不与在线索引互相回退。
//! 每次观测缓存包含失败或完整快照，失败不能被解释为不存在。
use super::{
    UNAVAILABLE,
    identity::{Endpoint, Live, Origin, Profile},
    observation,
    payload::Records,
    worker,
};
use crate::server::metadata::{fixed::Store, roots};
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeMap, io, path::Path};

// 即便来源相同也要比对目录代次；有些卷可能在两次探查之间发生替换。
struct Probe {
    identity: String,
    result: Result<Records, String>,
}

type Probes = BTreeMap<String, Probe>;

thread_local! {
    static OFFLINE: RefCell<Option<Probes>> = const { RefCell::new(None) };
    static CLOSING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// 缓存只活到独占段结束，防止下一轮比较沿用旧布局的读数。
pub(in crate::server::metadata) fn maintenance<T>(f: impl FnOnce() -> T) -> T {
    let outer = OFFLINE.with(|slot| slot.replace(Some(BTreeMap::new())));
    let result = f();
    OFFLINE.with(|slot| slot.replace(outer));
    result
}

/// 真正关窗时只使用本轮明确封存的观测，而不是页面运行中的读数。
pub(in crate::server::metadata) fn closing<T>(id: &str, f: impl FnOnce() -> T) -> T {
    let outer = CLOSING.with(|slot| slot.replace(Some(id.into())));
    let result = f();
    CLOSING.with(|slot| slot.replace(outer));
    result
}

// 借用关闭会话到本次比较结束，不能在其他线程复用该状态。
pub(super) fn close_id<T>(f: impl FnOnce(Option<&str>) -> T) -> T {
    CLOSING.with(|slot| f(slot.borrow().as_deref()))
}

pub(super) fn active() -> bool {
    OFFLINE.with(|slot| slot.borrow().is_some())
}

/// 同一轮按来源读取一次，避免每次比较都重新启动专用档案进程。
pub(super) fn probe_records(endpoint: Endpoint<'_>) -> Result<Records, String> {
    OFFLINE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let cache = slot.as_mut().expect("独占 Chromium 维护范围");
        read_probe(cache, endpoint)
    })
}

fn read_probe(cache: &mut Probes, endpoint: Endpoint<'_>) -> Result<Records, String> {
    let source = endpoint.origin.address;
    let existing = cache.get(source);
    if let Some(probe) = existing.filter(|probe| probe.identity == endpoint.profile.identity) {
        return probe.result.clone();
    }
    let probe = Probe::from_worker(endpoint);
    let result = probe.result.clone();
    cache.insert(source.into(), probe);
    result
}

impl Probe {
    // 子进程错误不回传路径或私有输出，只标记该档案在当前来源不可达。
    fn from_worker(endpoint: Endpoint<'_>) -> Self {
        let result = worker::run(endpoint, None).map_err(|_| UNAVAILABLE.into());
        Self { identity: endpoint.profile.identity.clone(), result }
    }
}

/// 预检和发布只比较独占扫描读取的原值。内层 None 才是已证实的键不存在。
pub(super) fn confirmed(endpoint: Endpoint<'_>, role: &str) -> Option<Option<Value>> {
    OFFLINE.with(|slot| {
        let slot = slot.borrow();
        let probed = slot.as_ref()?.get(endpoint.origin.address)?;
        let records = probed.result.as_ref().ok()?;
        let same_profile = probed.identity == endpoint.profile.identity;
        same_profile.then_some(records)?.visible_value(role)
    })
}

impl Records {
    fn visible_value(&self, role: &str) -> Option<Option<Value>> {
        if self.blocked(role) {
            return None;
        }
        let value = self.records.get(role).cloned();
        Some(value)
    }
}

/// 以已核对的整份回读刷新缓存，后续选中的同源角色用更新后的现场比较。
pub(super) fn replace(endpoint: Endpoint<'_>, records: Records) {
    let probe = Probe { identity: endpoint.profile.identity.clone(), result: Ok(records) };
    OFFLINE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let cache = slot.as_mut().expect("独占 Chromium 维护范围");
        cache.insert(endpoint.origin.address.into(), probe);
    });
}

/// 正式开启本轮会话后，保留启动前的成功读数。原档案不可达或已换卷时不登记观测。
pub(in crate::server::metadata) fn remember_offline(store: &mut Store, id: &str) -> io::Result<()> {
    let Some(probes) = OFFLINE.with(|slot| slot.borrow_mut().as_mut().map(std::mem::take)) else {
        return Ok(());
    };
    let mut catalog = observation::origins(store)?;
    let available_profile = roots().and_then(|(data, _)| Profile::locate(&data).map(|profile| (data, profile)));
    let Ok((data, profile)) = available_profile else {
        return Ok(());
    };
    // 只有成功保留本轮观测后，来源目录才需要纳入之后的在线扫描。
    let mut touched = false;
    let host = Remembered { data: &data, profile: &profile, id };
    for (source, probe) in probes {
        if host.save(store, &source, probe)? {
            touched |= catalog.insert(source);
        }
    }
    if touched {
        observation::save_origins(store, catalog)?;
    }
    Ok(())
}

// 保留观测时不能重新探查已释放的业务上下文，直接复用独占阶段保存的读数。
struct Remembered<'a> {
    data: &'a Path,
    profile: &'a Profile,
    id: &'a str,
}

impl Remembered<'_> {
    fn save(&self, store: &mut Store, source: &str, probe: Probe) -> io::Result<bool> {
        if self.profile.identity != probe.identity {
            return Ok(false);
        }
        let Ok(records) = probe.result else {
            return Ok(false);
        };
        let origin = Origin::new(source)?;
        let live = Live { endpoint: Endpoint { origin: &origin, profile: self.profile }, id: self.id };
        self.profile.bind(self.data, store)?;
        observation::save(store, observation::Current { live, closed: false, records })?;
        Ok(true)
    }
}
