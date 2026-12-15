//! 单独验证适配器元数据、发行包归属和已发布文件。

use super::{Dx12, Source, artifacts, invalid, stable_tag, valid_renderer_argument};
use crate::server::{filesystem::open_existing, game_install::manifest::hex, migoto::packages, task_cache::open_record};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

use crate::server::migoto::{Protocol, registry};

// tag 约束下载收据，sha256 约束解包后的 INI；两者不是同一份证明。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Dx12Adapter {
    id: String,
    pub(in crate::server::migoto) version: String,
    sha256: String,
}

impl Dx12Adapter {
    pub(in crate::server::migoto) fn package(&self) -> &str {
        &self.id
    }

    pub(crate) fn ini(&self, data: &Path) -> io::Result<PathBuf> {
        // 将读盘的真实原因与请求的发行版一起返回，区分离线、收据损坏和正文缺失。
        self.published_ini(data).map_err(|error| io::Error::new(error.kind(), format!("ZZMIDX12 {}：{error}", self.version)))
    }

    fn published_ini(&self, data: &Path) -> io::Result<PathBuf> {
        let files = packages::downloaded(data, self.package(), &self.version)?;
        let name = artifacts::adapter_config()?;
        // 验证受管文件的位置；会话在复制时核对同一打开句柄的摘要。
        open_record(&open_existing(&files)?, name.as_ref())?.ok_or_else(|| invalid(format!("已下载的发行包缺少根目录 {name}。")))?;
        Ok(files.join(name))
    }

    fn valid(&self) -> bool {
        registry::package(&self.id, Protocol::Adapter) && stable_tag(&self.version, 'V') && hex(&self.sha256, 64)
    }
}

// Vulkan 元数据只说明验证状态，不包含任何可执行配置。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Vulkan {
    importer: String,
    version: String,
}

impl Vulkan {
    fn valid_for(&self, source: &Source) -> bool {
        registry::status(&self.importer, "vulkan") && source.game_id.is_some() && stable_tag(&self.version, 'v')
    }
}

fn adapter(source: &Source) -> Option<&Dx12Adapter> {
    source.dx12.as_ref()?.adapter.as_ref()
}

impl Dx12 {
    fn valid(&self) -> bool {
        // 必须是已登记的单文件代理，不能用状态记录或插件包替换。
        self.proxy().is_ok_and(|id| registry::package(id, Protocol::Proxy))
            && valid_renderer_argument(&self.argument)
            && stable_tag(&self.version, 'v')
            && hex(&self.sha256, 64)
    }
}

pub(super) fn validate_dx12_source(source: &Source) -> io::Result<()> {
    // 明确拒绝不同后端混用。状态字段仍不包含可执行参数或资源凭据。
    let conflict = source.wwmi_dx12.is_some() || source.dx12_status.is_some() || source.vulkan.is_some();
    if source.dx12.as_ref().is_some_and(|dx12| conflict || source.game_id.is_none() || !dx12.valid()) {
        return Err(invalid(format!("来源 {} 的 ProjectBunny DX12 固定版本、摘要或启动参数无效。", source.id)));
    }
    if source.dx12_status.as_ref().is_some_and(|status| {
        source.vulkan.is_some()
            || source.game_id.is_none()
            || !registry::status(&status.importer, "dx12Status")
            || !stable_tag(&status.version, 'v')
    }) {
        return Err(invalid(format!("来源 {} 的 WWMI-DX12-RT 状态无效。", source.id)));
    }
    Ok(())
}

pub(super) fn validate_wwmi_mapping(source: &Source) -> io::Result<()> {
    // 原版和同一技术族的 RT 状态可以共存，但不能挪用另一种后端的依赖。
    if let Some(mapping) = &source.wwmi_dx12
        && (source.vulkan.is_some()
            || source.game_id.is_none()
            || !registry::package(&mapping.package, Protocol::Addon)
            || mapping.reshade.as_deref().is_some_and(|id| !artifacts::is_installer(id)))
    {
        return Err(invalid(format!("来源 {} 的 WWMI-DX12 原版游戏或发行包映射无效。", source.id)));
    }
    // 会话布局只属于可执行的原版映射，不能通过单独登记配置开启模式。
    if source.wwmi_session.as_ref().is_some_and(|session| source.wwmi_dx12.is_none() || !session.valid()) {
        return Err(invalid(format!("来源 {} 的 [sources.wwmi_session] 需要原版映射、有效 argument 和相对 client_root。", source.id)));
    }
    Ok(())
}

pub(super) fn validate_source(source: &Source) -> io::Result<()> {
    if adapter(source).is_some_and(|adapter| !adapter.valid()) {
        return Err(invalid(format!("来源 {} 的 ZZMIDX12 固定版本或摘要无效。", source.id)));
    }
    if source.vulkan.as_ref().is_some_and(|vulkan| !vulkan.valid_for(source)) {
        return Err(invalid(format!("来源 {} 的 EFMI-Vulkan 状态无效。", source.id)));
    }
    Ok(())
}

// 单个条目合法还不够：游戏引用的可下载包必须存在于同一批清单中。
pub(super) fn validate_registration(sources: &[Source], ids: &HashSet<&str>) -> io::Result<()> {
    // 独立发行包必须先登记，游戏映射才能使用对应运行库。
    if sources.iter().filter_map(|s| s.wwmi_dx12.as_ref()).any(|m| !ids.contains(m.package.as_str())) {
        return Err(invalid("已登记 WWMI-DX12 原版但缺少独立的发行包来源。"));
    }
    if !ids.contains(artifacts::installer()?) && sources.iter().any(Source::uses_reshade) {
        return Err(invalid("已登记托管 ReShade 但缺少完整附加组件发行包。"));
    }
    if sources.iter().filter_map(adapter).any(|adapter| !ids.contains(adapter.package())) {
        return Err(invalid("已登记 ZZMIDX12 但缺少独立的发行包来源。"));
    }
    Ok(())
}

impl Source {
    pub(super) fn uses_reshade(&self) -> bool {
        self.wwmi_dx12.as_ref().and_then(|mapping| mapping.reshade.as_ref()).is_some()
    }
}
