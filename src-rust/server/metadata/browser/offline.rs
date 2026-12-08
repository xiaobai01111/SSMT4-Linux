//! 离线读数要求独占布局租约，或在共享布局下独占锁定原 Chromium 档案。
//! 正常模式仍以在线页面为权威；此处缓存不与在线索引互相回退。
//! 每次观测缓存包含失败或完整快照，失败不能被解释为不存在。
use super::{
    RECOVERY_ORIGIN, UNAVAILABLE,
    identity::{Endpoint, Live, Origin, Profile},
    observation,
    payload::Records,
    rebuild::probe,
    unavailable,
};
use crate::server::metadata::{fixed::Store, roots, scan::state, sql};
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeMap, fs::File, io};

// 即便来源相同也要比对目录代次；有些卷可能在两次探查之间发生替换。
struct Probe {
    identity: String,
    directory: File,
    result: Result<Records, String>,
}

type Probes = BTreeMap<String, Probe>;

#[derive(Default)]
struct Maintenance {
    probes: Probes,
    archive: Option<File>,
}

thread_local! {
    static OFFLINE: RefCell<Option<Maintenance>> = const { RefCell::new(None) };
    static CLOSING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// 缓存只活到独占段结束，防止下一轮比较沿用旧布局的读数。
pub(in crate::server::metadata) fn maintenance<T>(f: impl FnOnce() -> T) -> T {
    with_maintenance(Maintenance::default(), f)
}

fn with_maintenance<T>(scope: Maintenance, f: impl FnOnce() -> T) -> T {
    let outer = OFFLINE.with(|slot| slot.replace(Some(scope)));
    let result = f();
    OFFLINE.with(|slot| slot.replace(outer));
    result
}

/// 临时窗口可以继续持有共享布局租约；只有未交给原 Chromium 窗口的档案才可离线读。
pub(in crate::server::metadata) fn archive_check<T>(
    store: &mut Store,
    read: impl FnOnce(&mut Store, &Profile) -> io::Result<T>,
) -> io::Result<T> {
    let (data, _) = roots()?;
    let profile = Profile::locate(&data)?;
    profile.require_binding(store)?;
    let archive = profile.open_handoff()?;
    // 与桌面宿主使用同一目录锁，不关闭窗口或放弃活动业务的布局租约。
    archive.try_lock().map_err(io::Error::from)?;
    profile.verify_handoff()?;
    let inspect = || read(store, &profile);
    with_maintenance(Maintenance { archive: Some(archive), ..Maintenance::default() }, inspect)
}

pub(super) fn checking_archive() -> bool {
    OFFLINE.with(|slot| slot.borrow().as_ref().is_some_and(|scope| scope.archive.is_some()))
}

pub(in crate::server::metadata) fn attempted() -> bool {
    OFFLINE.with(|slot| slot.borrow().as_ref().is_some_and(|scope| !scope.probes.is_empty()))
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

pub(in crate::server::metadata) fn active() -> bool {
    OFFLINE.with(|slot| slot.borrow().is_some())
}

/// 同一轮按来源读取一次，避免每次比较都重新启动专用档案进程。
pub(super) fn probe_records<T>(endpoint: Endpoint<'_>, read: impl FnOnce(&Records) -> T) -> Result<T, String> {
    OFFLINE.with_borrow_mut(|slot| {
        let scope = slot.as_mut().expect("独占 Chromium 维护范围");
        scope.read_probe(endpoint)?.result.as_ref().map(read).map_err(Clone::clone)
    })
}

impl Maintenance {
    fn read_probe(&mut self, endpoint: Endpoint<'_>) -> Result<&Probe, String> {
        // 档案复核固定的是已锁定目录，不能因同名路径换件而访问另一个目录。
        if self.archive.as_ref().is_some_and(|held| !endpoint.profile.matches_directory(held).unwrap_or(false)) {
            return Err(UNAVAILABLE.into());
        }
        let source = endpoint.origin.address;
        if let Some(probe) = self.probes.get(source) {
            endpoint.profile.verify_handoff().map_err(|_| UNAVAILABLE.to_owned())?;
            if !probe.matches(endpoint.profile) {
                return Err(UNAVAILABLE.into());
            }
        } else {
            self.probes.insert(source.into(), Probe::from_worker(endpoint)?);
        }
        Ok(&self.probes[source])
    }
}

impl Probe {
    // 子进程错误不回传路径或私有输出，只标记该档案在当前来源不可达。
    fn from_worker(endpoint: Endpoint<'_>) -> Result<Self, String> {
        let directory = endpoint.profile.open_handoff().map_err(|_| UNAVAILABLE.to_owned())?;
        let result = probe::snapshot(endpoint).map_err(|_| UNAVAILABLE.into());
        Ok(Self { identity: endpoint.profile.identity.clone(), directory, result })
    }

    fn matches(&self, profile: &Profile) -> bool {
        self.identity == profile.identity && profile.matches_directory(&self.directory).unwrap_or(false)
    }
}

/// 预检和发布只比较独占扫描读取的原值。内层 None 才是已证实的键不存在。
pub(super) fn confirmed(endpoint: Endpoint<'_>, role: &str) -> Option<Option<Value>> {
    OFFLINE.with(|slot| {
        let slot = slot.borrow();
        let probed = slot.as_ref()?.probes.get(endpoint.origin.address)?;
        let records = probed.result.as_ref().ok()?;
        probed.matches(endpoint.profile).then_some(records)?.visible_value(role)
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
pub(super) fn replace(endpoint: Endpoint<'_>, records: Records) -> io::Result<()> {
    let directory = endpoint.profile.open_handoff()?;
    let probe = Probe { identity: endpoint.profile.identity.clone(), directory, result: Ok(records) };
    OFFLINE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let scope = slot.as_mut().expect("独占 Chromium 维护范围");
        scope.probes.insert(endpoint.origin.address.into(), probe);
    });
    Ok(())
}

// 成功重建是唯一允许本轮离线缓存换代的路径。
pub(super) fn keep_profile(identity: &str) {
    OFFLINE.with_borrow_mut(|slot| {
        let Some(scope) = slot else { return };
        scope.probes.retain(|_, probe| probe.identity == identity);
    });
}

/// 正式开启本轮会话后，保留启动前的成功读数。原档案不可达或已换卷时不登记观测。
pub(in crate::server::metadata) fn remember_offline(store: &mut Store, id: &str, verified: bool) -> io::Result<()> {
    let Some(probes) = OFFLINE.with(|slot| slot.borrow_mut().as_mut().map(|scope| std::mem::take(&mut scope.probes))) else {
        return Ok(());
    };
    if !verified || probes.values().all(|probe| probe.result.is_err()) {
        // 重置判断仍未解决，不能用探查产生的空读数替换上一轮观测。
        return Ok(());
    }
    let (data, _) = roots()?;
    let profile = Profile::locate(&data)?;
    profile.verify_handoff()?;
    let resolved = state::<String>(&store.db, RECOVERY_ORIGIN)?;
    let host = Remembered { profile: &profile, id, resolved: resolved.as_deref() };
    host.save_all(store, probes)
}

// 保留观测时不能重新探查已释放的业务上下文，直接复用独占阶段保存的读数。
struct Remembered<'a> {
    profile: &'a Profile,
    id: &'a str,
    resolved: Option<&'a str>,
}

impl Remembered<'_> {
    fn save_all(&self, store: &mut Store, probes: Probes) -> io::Result<()> {
        let mut catalog = observation::origins(&store.db)?;
        let mut touched = false;
        // 只有成功保留本轮观测后，来源目录才需要纳入之后的在线扫描。
        for (source, probe) in probes {
            if self.save(store, &source, probe)? {
                touched |= catalog.insert(source);
            }
        }
        if touched {
            observation::save_origins(&store.db, catalog)?;
        }
        Ok(())
    }

    fn save(&self, store: &mut Store, source: &str, probe: Probe) -> io::Result<bool> {
        let matches = probe.matches(self.profile);
        let Ok(records) = probe.result else {
            return Ok(false);
        };
        if !matches {
            return Err(unavailable());
        }
        let origin = Origin::new(source)?;
        let live = Live { endpoint: Endpoint { origin: &origin, profile: self.profile }, id: self.id };
        let complete = records.unreadable.is_empty();
        self.profile.bind(store)?;
        observation::save(store, observation::Current { live, closed: false, records })?;
        if complete {
            observation::recheck(&store.db, source, false)?;
        }
        // 只解除已从同一档案独占复核通过的来源；失联或换盘仍保留恢复请求。
        if self.resolved == Some(source) {
            self.profile.verify_handoff()?;
            store.db.execute("DELETE FROM state WHERE name=?", [RECOVERY_ORIGIN]).map_err(sql)?;
        }
        Ok(true)
    }
}
