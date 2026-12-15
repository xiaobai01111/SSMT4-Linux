//! 恢复仅由独占维护触发，先验证读取见证和候选，发布后核对真实回读值。
//! 验证不启动普通业务，也不通过预检根目录推测 Chromium 的现场值。
//! 只有独占阶段已取得的成功观测提供 before；无法读取不会发出空覆盖。
use super::{
    identity::{Endpoint, FILE_ORIGIN, Origin, Profile, store, supports_deletion},
    observation, offline,
    payload::{Records, bad_record, validate},
    rebuild::release_held,
    unavailable, worker,
};
use crate::server::metadata::{Item, invalid, plan::ReadOnly, scan};
use rusqlite::Connection;
use serde_json::Value;
use std::io;

/// 预检发送同样的候选和前态，但子进程不能提交储存事务。
pub(in crate::server::metadata) fn preflight(item: &Item) -> io::Result<()> {
    restore_item(item, Mode::Preflight)
}

/// 发布成功后的回读会供本轮其他选项和整批复检使用。
pub(in crate::server::metadata) fn restore(item: &Item) -> io::Result<()> {
    restore_item(item, Mode::Apply)
}

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Preflight,
    Apply,
}

// 从已登记来源反查索引键的真实来源；不能由候选载荷自己提供 origin。
fn restore_item(item: &Item, mode: Mode) -> io::Result<()> {
    let store = store()?;
    let profile = Profile::current(&store)?;
    profile.check_binding(&store)?;
    let mut catalog = observation::origins(&store.db)?;
    catalog.insert(FILE_ORIGIN.into());
    for address in catalog {
        let origin = Origin::new(&address)?;
        if item.key.starts_with(origin.digest.as_str()) {
            return mode.run(&store.db, Endpoint { origin: &origin, profile: &profile }, item);
        }
    }
    Err(unavailable())
}

// 这两个阶段共用身份、候选和现场比较规则；唯一不同是是否允许写入。
impl Mode {
    fn run(self, db: &Connection, endpoint: Endpoint<'_>, item: &Item) -> io::Result<()> {
        let role = endpoint.origin.indexed_role(&item.kind, &item.key)?;
        let next = candidate(item, &role)?;
        let before = offline::confirmed(endpoint, &role).ok_or_else(unavailable)?;
        endpoint.profile.check_write_mount().map_err(|error| ReadOnly::Target.classify(error))?;
        let actual = self.change(endpoint, &role, (before.as_ref(), next))?;
        // 预检不能改缓存；成功发布的回读才会成为本轮后续检查所见的现场。
        if matches!(self, Self::Apply) {
            offline::replace(endpoint, actual)?;
            release_held(db, endpoint.profile, (&item.kind, &item.key))?;
        }
        Ok(())
    }

    pub(super) fn change(
        self,
        endpoint: Endpoint<'_>,
        role: &str,
        (before, next): (Option<&Value>, Option<&Value>),
    ) -> io::Result<Records> {
        let verify = matches!(self, Self::Preflight);
        let change = worker::Change { role, before, after: next, verify_only: verify.then_some(true) };
        // Electron 事务会比较它看到的严格原值，不仅凭之前的离线快照覆盖。
        let actual =
            if super::native::restore(endpoint, &change)? { worker::run(endpoint, None)? } else { worker::run(endpoint, Some(change))? };
        let (expected, failure) =
            if verify { (before, "Chromium 预检期间源值已改变") } else { (next, "Chromium 写入后回读不符") };
        let read_back = actual.records.get(role);
        if actual.blocked(role) || !scan::equivalent(read_back, expected) {
            return Err(invalid(failure));
        }
        endpoint.profile.verify_handoff()?;
        Ok(actual)
    }
}

fn candidate<'a>(item: &'a Item, role: &str) -> io::Result<Option<&'a Value>> {
    if !is_tombstone(&item.value) {
        validate(role, &item.value)?;
        return Ok(Some(&item.value));
    }
    if !supports_deletion(&item.kind) {
        return Err(bad_record());
    }
    Ok(None)
}

// 删除是当前格式下的显式操作，普通对象带有同名字段不应被当作删除凭据。
fn is_tombstone(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| fields.len() == 2)
        && value["formatVersion"].as_u64() == Some(1)
        && value["deleted"].as_bool() == Some(true)
}
