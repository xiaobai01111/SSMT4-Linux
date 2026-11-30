//! 发行附件由活动来源选择；下载中心管理传输，部署只读取已发布版本。

mod archive;
mod cache;
mod github;
mod plan;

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
// 来源清单只选择附件，传输预算不由上游元数据放宽。
const ZIP_LIMIT: u64 = 64 * 1024 * 1024;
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
    let data = dirs.data_dir();
    let source = sources::package(&data, &request.source)?;
    // 离线列表只访问已提交的缓存目录和本地来源配置。
    match (action, request.version.as_deref()) {
        ("local", None) => serde_json::to_writer(out, &cache::list(&data, &source.id)?)?,
        ("releases", None) => serde_json::to_writer(out, &github::releases(&source)?)?,
        _ => return Err(invalid("无效的 3DMigoto 附件操作或发行标签。")),
    }
    Ok(())
}

fn request_source(data: &Path, source: &str, version: &str) -> io::Result<sources::PackageSource> {
    if !valid_tag(version) {
        return Err(invalid("3DMigoto 发行标签无效。"));
    }
    sources::package(data, source)
}

/// 提交前只核对本地来源配置和发行标签，不查询 GitHub。
pub(crate) fn validate_request(data: &Path, source: &str, version: &str) -> io::Result<()> {
    request_source(data, source, version).map(|_| ())
}

pub(crate) fn resolve(data: &Path, source: &str, version: &str) -> io::Result<PackagePlan> {
    github::release(request_source(data, source, version)?, version)
}

/// 已发布任务可以离线对账，不依赖当前活动清单仍登记原来源。
pub(crate) fn contains(data: &Path, source: &str, version: &str) -> io::Result<bool> {
    if !valid_id(source) || !valid_tag(version) {
        return Err(invalid("3DMigoto 来源或发行标签无效。"));
    }
    cache::contains(data, source, version)
}

/// 部署只消费已发布的版本目录，具体 DLL 签名由部署端复核。
pub(super) fn downloaded(data: &Path, source: &str, version: &str) -> io::Result<PathBuf> {
    if !valid_tag(version) {
        return Err(invalid("3DMigoto 发行标签无效。"));
    }
    let source = sources::package(data, source)?;
    cache::downloaded(data, &source.id, version)
}
