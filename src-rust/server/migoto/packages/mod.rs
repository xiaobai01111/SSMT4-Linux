//! 发行附件由活动来源选择；下载中心管理传输，部署只读取已发布版本。

mod archive;
mod cache;
mod github;
mod plan;

pub(crate) use super::sources::PackageSource;
pub(crate) use cache::publish;
pub(crate) use plan::PackagePlan;

use super::{invalid, sources};
use crate::server::{filesystem::UserDirs, game_install::manifest::valid_id};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const LIBRARY: &str = "xxmi-libs";
const MANIFEST: &str = "Manifest.json";
const RESHADE_LIBRARY: &str = "ReShade64.dll";
// 来源清单只选择附件，传输预算不由上游元数据放宽。
pub(super) const ZIP_LIMIT: u64 = 64 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 1024 * 1024;
const REQUEST_LIMIT: u64 = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    source: String,
    version: Option<String>,
}

// 下载大小是 ZIP 附件字节数；不计同一版本的伴随清单或解包后文件。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Version<S = String> {
    version: S,
    size: u64,
    published_at: S,
}

// 托管发行与本地收据都暴露 ZIP 摘要，桌面不按标签单独判断是否安装。
#[derive(Serialize)]
struct PackageRow {
    #[serde(flatten)]
    version: Version,
    #[serde(skip_serializing_if = "Option::is_none")]
    downloadable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

// 活动上游的发行标签是单个路径分量，保留预发行及构建版本的原始拼写。
pub(super) fn valid_tag(tag: &str) -> bool {
    tag.len() <= 128
        && tag.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
}

fn read_request(input: impl Read) -> io::Result<Request> {
    // 多取一个字节，防止截断后的 IPC 对象被当作完整请求。
    let mut bytes = Vec::new();
    input.take(REQUEST_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > REQUEST_LIMIT {
        return Err(invalid("3DMigoto 附件请求超过 4 KiB。"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn package_action(action: &str, input: impl Read, out: impl Write) -> io::Result<()> {
    let request = read_request(input)?;
    let dirs = UserDirs::current()?;
    let rows = package_rows(&dirs.data_dir(), action, request)?;
    Ok(serde_json::to_writer(out, &rows)?)
}

fn package_rows(data: &Path, action: &str, request: Request) -> io::Result<Vec<PackageRow>> {
    // 离线列表不依赖活动清单；ReShade 还按随包凭据复核发布的 DLL。
    match (action, request.version.as_deref()) {
        ("local", None) if valid_id(&request.source) => cache::list(data, &request.source),
        ("releases", None) => releases(data, &request.source),
        _ => Err(invalid("无效的 3DMigoto 附件操作、来源或发行标签。")),
    }
}

fn releases(data: &Path, id: &str) -> io::Result<Vec<PackageRow>> {
    let source = sources::package(data, id)?;
    if let Some(pin) = source.pinned {
        let version = Version { version: pin.version, size: pin.size, published_at: pin.published_at };
        // 此来源只发布活动清单指定的固定附件，不查询其他发行。
        return Ok(vec![PackageRow { version, downloadable: Some(true), sha256: Some(crate::checksum::hex(pin.sha256)) }]);
    }
    github::releases(&source)
}

fn request_source(data: &Path, source: &str, version: &str) -> io::Result<sources::PackageSource> {
    if !valid_tag(version) {
        return Err(invalid("3DMigoto 发行标签无效。"));
    }
    let source = sources::package(data, source)?;
    if source.pinned.as_ref().is_some_and(|pin| pin.version != version) {
        return Err(invalid(format!("{} 不支持所请求的发行标签 {version}。", source.id)));
    }
    Ok(source)
}

/// 提交前只核对本地来源配置、发行标签和收据，不查询 GitHub。
pub(crate) fn requested_install(data: &Path, source: &str, version: &str) -> io::Result<(bool, PackageSource)> {
    let source = request_source(data, source, version)?;
    Ok((selected_installed(data, &source, version)?, source))
}

/// 使用入队时的选择重新对账，不重新读取可能已切换的活动清单。
pub(crate) fn selected_installed(data: &Path, source: &PackageSource, version: &str) -> io::Result<bool> {
    cache::contains(data, (&source.id, version), source.pinned.as_ref().map(sources::PinnedRelease::installer))
}

/// 只判断是否需要在账本锁之外重新核对缓存。
pub(crate) fn receipt_present(data: &Path, key: (&str, &str)) -> io::Result<bool> {
    cache::present(data, key)
}

fn resolve(source: PackageSource, version: &str) -> io::Result<PackagePlan> {
    let Some(pin) = source.pinned else { return github::release(source, version) };
    // 附件名来自已核准的直接地址或单一发行模式。
    let (name, download_url, runtime_sha256) = match pin.direct {
        Some(direct) => (sources::direct_name(&direct.url)?.to_owned(), direct.url, Some(direct.runtime_sha256)),
        None => {
            let name = source.patterns[0].replace(sources::marker(&source.id), sources::zip_tag(&source.id, &pin.version));
            (name, source.urls.download_url, None)
        }
    };
    let zip = plan::Attachment { name, size: pin.size, sha256: Some(pin.sha256) };
    let plan = PackagePlan {
        source: source.id,
        repo: source.repo,
        version: pin.version,
        published_at: pin.published_at,
        zip,
        manifest: None,
        download_url: Some(download_url),
        runtime_sha256,
    };
    plan.validate(&plan.source, version)?;
    Ok(plan)
}

/// 已排队的版本使用自己的来源快照，不随清单更新或恢复重启而改选附件。
pub(crate) fn resolve_unless_cached(
    data: &Path,
    (source, version): (&str, &str),
    selected: Option<PackageSource>,
) -> io::Result<Option<PackagePlan>> {
    let Some(selected) = selected else {
        // 旧记录只有 ID 和标签。可核对已发布缓存，但不能猜测未曾记录的仓库和附件。
        let (installed, _) = requested_install(data, source, version)?;
        return if installed { Ok(None) } else { Err(invalid("旧排队任务未记录发行来源或附件，请重新提交下载。")) };
    };
    selected.check(source, version)?;
    if sources::pinned_package(source) {
        let plan = resolve(selected, version)?;
        return Ok((!contains_plan(data, &plan)?).then_some(plan));
    }
    if cache::contains(data, (source, version), None)? {
        return Ok(None);
    }
    resolve(selected, version).map(Some)
}

/// 已发布任务使用冻结计划对账，不依赖活动清单。
pub(crate) fn contains_plan(data: &Path, plan: &PackagePlan) -> io::Result<bool> {
    cache::contains(data, (&plan.source, &plan.version), plan.pinned_installer())
}

/// 部署只消费已发布的版本目录，具体 DLL 签名由部署端复核。
pub(super) fn downloaded(data: &Path, source: &str, version: &str) -> io::Result<PathBuf> {
    if !valid_tag(version) {
        return Err(invalid("3DMigoto 发行标签无效。"));
    }
    let source = sources::package(data, source)?;
    cache::downloaded(data, (&source.id, version), None)
}

pub(super) fn pinned_files(data: &Path, id: &str, version: &str) -> io::Result<PathBuf> {
    let source = request_source(data, id, version)?;
    let pin = source.pinned.ok_or_else(|| invalid("未登记固定的 3DMigoto 版本。"))?;
    cache::downloaded(data, (id, version), Some((pin.size, &pin.sha256)))
}

// 以启动快照中的固定 ZIP 对账，不重新读取可能已更新的活动资源清单。
pub(super) fn wwmi_dx12_files(data: &Path, version: &str, expected: (u64, &[u8; 32])) -> io::Result<PathBuf> {
    cache::downloaded(data, (sources::WWMI_DX12, version), Some(expected))
}

// 缓存仅返回正文目录；直接安装器最终只向会话提供固定的 64 位 DLL。
pub(super) fn reshade_library(data: &Path, version: &str, expected: (u64, &[u8; 32])) -> io::Result<PathBuf> {
    cache::downloaded(data, (sources::RESHADE_ADDON, version), Some(expected)).map(|files| files.join(RESHADE_LIBRARY))
}

#[cfg(test)]
mod tests;
