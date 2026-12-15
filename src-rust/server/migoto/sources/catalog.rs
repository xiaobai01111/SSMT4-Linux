//! 清单头只存签名。域分隔符与完整正文一起验签，版本、活动选择和历史记录不能分开替换。

mod trust;

use super::{ResourceVersion, Sources, decode, invalid, read_sources, source_path};
use crate::server::filesystem::UserDirs;
use crate::server::resource_updater::manifest::signed_package_path;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use std::{
    io,
    path::Path,
    sync::{Arc, LazyLock, Mutex},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub overtone: String,
    pub compiler: String,
    pub reshade: String,
}

fn rejected() -> io::Error {
    invalid("签名包清单缺少有效的 Ed25519 发行签名，请恢复已签名的资源清单。")
}

// 只有单元测试的独立进程能够为本地 HTTPS 夹具注入临时公钥。
#[cfg(test)]
static TEST_KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();

fn public_key(policy: &trust::Policy) -> &[u8; 32] {
    #[cfg(test)]
    if let Some(key) = TEST_KEY.get() {
        return key;
    }
    &policy.public_key
}

// 先从原字节切出首行，保留正文换行和注释。不能对重排后的 TOML 或部分字段验签。
fn authenticate(bytes: &[u8], policy: &trust::Policy, key: &[u8]) -> io::Result<()> {
    let end = bytes.iter().position(|b| *b == b'\n').ok_or_else(rejected)?;
    let raw = bytes[..end].strip_prefix(policy.signature_header.as_bytes()).ok_or_else(rejected)?;
    let signature = decode::<64>(std::str::from_utf8(raw).map_err(|_| rejected())?).map_err(|_| rejected())?;
    let message = [policy.signature_domain.as_bytes(), &bytes[end + 1..]].concat();
    UnparsedPublicKey::new(&ED25519, key).verify(&message, &signature).map_err(|_| rejected())
}

// 候选清单只在当前检查中生效。缓存键是逐字节相等的正文，未发布候选不会替换磁盘上的活动选择。
struct Verified {
    bytes: Vec<u8>,
    policy: Arc<Sources>,
}

static LAST: Mutex<Option<Verified>> = Mutex::new(None);

pub(super) fn verify(bytes: &[u8]) -> io::Result<Arc<Sources>> {
    let mut last = LAST.lock().map_err(|_| invalid("无法读取 3DMigoto 发行记录"))?;
    if let Some(entry) = last.as_ref().filter(|entry| entry.bytes == bytes) {
        return Ok(Arc::clone(&entry.policy));
    }
    let trust = trust::configuration()?;
    authenticate(bytes, trust, public_key(trust))?;
    // 只缓存已经过历史记录边界检查的正文，失败绝不替换最近的有效条目。
    let policy: Sources = toml::from_slice(bytes).map_err(io::Error::other)?;
    policy.check_history()?;
    let policy = Arc::new(policy);
    *last = Some(Verified { bytes: bytes.to_vec(), policy: Arc::clone(&policy) });
    Ok(policy)
}

// 新字段独立触发验签。只回退 version 不能让旧协议接收新发行表。
fn requires_signature(config: &Sources, trust: &trust::Policy) -> bool {
    config.version >= Some(trust.first_signed_version)
        || config.release_selection.is_some()
        || !config.overtone_releases.is_empty()
        || !config.overtone_compilers.is_empty()
        || !config.reshade_releases.is_empty()
        || !config.release_routes.is_empty()
}

pub(super) fn verify_if_required(bytes: &[u8], config: &Sources) -> io::Result<Option<Arc<Sources>>> {
    let trust = trust::configuration()?;
    // 署名首行也触发验证，即使正文伪造了较早的版本并移除了历史记录。
    let required = bytes.starts_with(trust.signature_header.as_bytes()) || requires_signature(config, trust);
    required.then(|| verify(bytes)).transpose()
}

pub(super) fn native_release_tag_prefix() -> io::Result<&'static str> {
    Ok(&trust::configuration()?.native_release_tag_prefix)
}

// 旧映射缺少历史记录时用安装包内的签名资源；不接受旧活动映射自报的新来源。
static BUNDLED: LazyLock<io::Result<Arc<Sources>>> = LazyLock::new(|| {
    let (root, _) = crate::distribution::application()?.ok_or_else(rejected)?;
    let path = root.join("resource").join(signed_package_path()?);
    verify(&read_sources(&path)?)
});

pub(super) fn bundled() -> io::Result<&'static Sources> {
    BUNDLED.as_deref().map_err(|err| io::Error::new(err.kind(), err.to_string()))
}

// 无活动树和无权限是两种状态。只有确实缺失或使用旧格式才读随包基线。
fn active(path: &Path) -> io::Result<Option<Arc<Sources>>> {
    let bytes = match read_sources(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let trust = trust::configuration()?;
    if bytes.starts_with(trust.signature_header.as_bytes()) {
        return verify(&bytes).map(Some);
    }
    let config = toml::from_slice(&bytes).map_err(io::Error::other)?;
    verify_if_required(&bytes, &config)
}

// 每次从真实活动目录重开文件，旧任务只按已保存的版本查历史，不跟随新的选择。
pub(super) fn with_policy<T>(check: impl FnOnce(&Sources) -> io::Result<T>) -> io::Result<T> {
    // 下载工作器和普通桌面使用相同的数据根，开发宿主则实时观察工作树。
    let path = match crate::development_resources() {
        Some(root) => root.join(signed_package_path()?),
        None => source_path(&UserDirs::current()?.data_dir())?,
    };
    let policy = active(&path)?;
    match policy {
        Some(config) => check(&config),
        None => check(bundled()?),
    }
}

#[cfg(test)]
pub(crate) mod tests;
