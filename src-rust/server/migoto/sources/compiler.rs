//! 微软 DXC 与 Overtone 分别发布，补齐编译器不改变已有三件套的缓存和队列身份。

use super::{PackageSource, PinnedRelease, Source, Sources, artifacts, catalog, invalid, valid_pinned_release};
use crate::checksum::hex;
use serde::{Deserialize, Serialize};
use std::io;

// 历史夹具重建旧下载收据时使用当时的标识，生产路径只接受可信声明中的角色。
#[cfg(test)]
pub(in crate::server::migoto) const ID: &str = "overtone-dxc";
#[cfg(test)]
pub(in crate::server::migoto) const LIBRARY: &str = "dxcompiler.dll";

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct Compiler {
    pub(in crate::server::migoto) version: String,
    // 下载地址留在原生下载中心，启动快照只需要版本和 DLL 摘要。
    #[serde(skip_serializing)]
    url: String,
    sha256: String,
}

pub(in crate::server::migoto) fn unknown() -> io::Error {
    invalid("Overtone 的 DirectX Shader Compiler 与微软官方发行记录不符。")
}

// 冻结任务和离线收据只接受宿主明确批准的唯一版本，不能混用 ZIP 和 DLL 摘要。
pub(in crate::server::migoto) fn release(version: &str) -> io::Result<PinnedRelease> {
    catalog::with_policy(|policy| find(policy, version).cloned())
}

pub(super) fn find<'a>(policy: &'a Sources, version: &str) -> io::Result<&'a PinnedRelease> {
    // 同一版本必须精确命中一条已签名记录，不能因某条记录较新而覆盖旧缓存依据。
    let mut pins = policy.overtone_compilers.iter().filter(|item| item.version == version);
    let pin = pins.next().ok_or_else(unknown)?;
    let direct = pin.direct.as_ref().ok_or_else(unknown)?;
    if pins.next().is_some()
        || !valid_pinned_release(artifacts::compiler()?, (version, pin.size, &pin.published_at))
        || !direct.url.starts_with("https://")
        || !direct.url.ends_with(".zip")
    {
        return Err(unknown());
    }
    Ok(pin)
}

pub(in crate::server::migoto) fn source(version: &str) -> io::Result<PackageSource> {
    // 活动映射和排队恢复共用相同的直接附件协议，不接受额外的 GitHub 模板。
    let pin = release(version)?;
    Ok(PackageSource { id: artifacts::compiler()?.into(), repo: String::new(), patterns: Vec::new(), pinned: Some(pin), urls: None })
}

pub(super) fn select(pin: &PinnedRelease) -> io::Result<Compiler> {
    let direct = pin.direct.as_ref().ok_or_else(unknown)?;
    Ok(Compiler { version: pin.version.clone(), url: direct.url.clone(), sha256: hex(direct.runtime_sha256) })
}

pub(super) fn validate(source: &Source, policy: &Sources) -> io::Result<()> {
    // 编译器只附属于已登记的 Overtone 游戏，普通来源不能占用这个下载 ID。
    if source.id == artifacts::compiler()? {
        return Err(unknown());
    }
    let Some(mapping) = &source.overtone_compiler else { return Ok(()) };
    let direct = find(policy, &mapping.version)?.direct.as_ref().ok_or_else(unknown)?;
    if source.overtone.is_none() || direct.url != mapping.url || hex(direct.runtime_sha256) != mapping.sha256 {
        return Err(unknown());
    }
    Ok(())
}

pub(super) fn package(sources: &[Source]) -> io::Result<PackageSource> {
    let mut mappings = sources.iter().filter_map(|entry| entry.overtone_compiler.as_ref());
    let active = mappings.next().ok_or_else(unknown)?;
    // 每个下载 ID 只有一份活动选择，避免按游戏的排列顺序决定版本。
    if mappings.any(|mapping| mapping.version != active.version) {
        return Err(unknown());
    }
    source(&active.version)
}
