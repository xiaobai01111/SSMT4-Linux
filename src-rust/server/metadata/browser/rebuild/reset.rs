//! 浏览器恢复须分开证明数据根归属和原档案的实际状态。
use super::super::{
    capture,
    identity::{Endpoint, Origin, PROFILE_DIR, Profile},
    offline,
};
use super::{Original, RESET_EVIDENCE, Root, Store, empty_records, has_lost_values, probe, save, stale, state};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io, path::Path};

#[derive(PartialEq)]
pub(super) enum Assessment {
    ExistingValues,
    Empty,
    ProbedEmpty(BTreeSet<String>),
    Unverified,
}

#[derive(Deserialize, Serialize)]
struct EmptyEvidence {
    root: String,
    original: Original,
    origins: BTreeSet<String>,
}

// 独占回读的空值只对这一代逻辑来源和这一份文件见证有效。
pub(super) fn remember(store: &Store, (root, original): (&Root, Original), origins: BTreeSet<String>) -> io::Result<()> {
    let witness = EmptyEvidence { root: root.key.clone(), original, origins };
    save(&store.db, RESET_EVIDENCE, witness)
}

// 临时窗口没有在线原值；只有严格回读覆盖了全部来源、文件也未变时才可投影旧读数。
pub(in crate::server::metadata::browser) fn shared_empty(
    store: &Store,
    (data, profile): (&Path, &Profile),
    origins: &BTreeSet<String>,
) -> io::Result<bool> {
    let Some(witness) = evidence(store, origins)? else { return Ok(false) };
    let root = Root::open_owned(data.to_owned())?;
    let matched = witness.root == root.key && profile.identity == witness.original.identity;
    Ok(matched && root.original(PROFILE_DIR)?.as_ref() == Some(&witness.original))
}

fn evidence(store: &Store, origins: &BTreeSet<String>) -> io::Result<Option<EmptyEvidence>> {
    let witness = state::<EmptyEvidence>(&store.db, RESET_EVIDENCE)?;
    Ok(witness.filter(|seen| &seen.origins == origins))
}

// 缺失目录和已存在的空档案是两个不同的现场，发布日志会分别登记。
pub(super) fn assess(store: &Store, root: &Root, (old, original): (&str, Option<&Original>)) -> io::Result<Assessment> {
    let Some(original) = original else { return Ok(Assessment::Empty) };
    // 从固定目录取证；外部名称的替换不能改变已经固定的输入。
    let pinned = root.private_profile(PROFILE_DIR)?.ok_or_else(stale)?;
    let profile = pinned.profile()?;
    if profile.identity != original.identity {
        return Err(stale());
    }
    let replaced = profile.identity != old;
    if !replaced && !has_lost_values(&store.db, &profile, None)? {
        return Ok(Assessment::ExistingValues);
    }
    // 当前目录完全为空也是证据；共享阶段仍须重新核对这一代目录和完整来源集合。
    if original.empty {
        if offline::active() {
            return Ok(Assessment::ProbedEmpty(capture::origins(Some(store), Some(&profile))?));
        }
        return Ok(Assessment::Empty);
    }
    // 换代的目录必须像 Chromium，普通同名目录不能仅凭没有白名单键被认领。
    if replaced && !probe::recognizable_storage(&profile) {
        return Ok(Assessment::Unverified);
    }
    assess_storage(store, (&root.key, original), (&profile, replaced))
}

// 在线可确认的只有与独占探查时完全相同的目录，不能再打开真实 Chromium。
fn assess_storage(store: &Store, (root, original): (&str, &Original), (profile, replaced): (&Profile, bool)) -> io::Result<Assessment> {
    let origins = capture::origins(Some(store), Some(profile))?;
    if !offline::active() {
        let unchanged = evidence(store, &origins)?.is_some_and(|seen| seen.root == root && &seen.original == original);
        return Ok(if unchanged { Assessment::Empty } else { Assessment::Unverified });
    }
    let assessment = probe_sources(origins, profile)?;
    // 同一档案有实际值可逐项比较；新目录有值时则不能成为旧备份的隐式目标。
    if replaced && assessment == Assessment::ExistingValues {
        return Ok(Assessment::Unverified);
    }
    Ok(assessment)
}

fn probe_sources(origins: BTreeSet<String>, profile: &Profile) -> io::Result<Assessment> {
    // 单个来源有现值足以反证完全重置；单个读错则不足以证明为空。
    if origins.is_empty() {
        return Ok(Assessment::Unverified);
    }
    let mut readable = true;
    for address in &origins {
        let origin = Origin::new(address)?;
        match probe_source(Endpoint { origin: &origin, profile }) {
            Sample::ExistingValues => return Ok(Assessment::ExistingValues),
            Sample::Unverified => readable = false,
            Sample::Empty => (),
        }
    }
    Ok(if readable { Assessment::ProbedEmpty(origins) } else { Assessment::Unverified })
}

enum Sample {
    ExistingValues,
    Empty,
    Unverified,
}

// 进程失败与空快照必须区分；日志只包含操作系统类别，不带路径或记录值。
fn probe_source(endpoint: Endpoint<'_>) -> Sample {
    let sampled = probe::snapshot(endpoint);
    match sampled {
        Ok(records) if !records.records.is_empty() => Sample::ExistingValues,
        Ok(records) if empty_records(&records) => Sample::Empty,
        Ok(_) => Sample::Unverified,
        Err(error) => {
            log::debug!("无法离线核对 Chromium 档案：{}", error.kind());
            Sample::Unverified
        }
    }
}
