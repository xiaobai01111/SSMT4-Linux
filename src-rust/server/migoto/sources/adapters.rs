//! 单独验证适配器元数据、发行包归属和已发布文件。

use super::{Source, invalid, stable_tag};
use crate::server::{filesystem::open_existing, game_install::manifest::hex, migoto::packages, task_cache::open_record};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

// 同一个下载 ID 不能改指同名叉库或仓库中的另一种附件。
const ZZMIDX12: &str = "zzmidx12";

// tag 约束下载收据，sha256 约束解包后的 INI；两者不是同一份证明。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Dx12Adapter {
    id: AdapterId,
    version: String,
    sha256: String,
}

// 拒绝未实现的适配器名字，不能把它们解释成路径或外部程序。
#[derive(Debug, Deserialize, Serialize)]
enum AdapterId {
    #[serde(rename = "zzmidx12")]
    Zzmidx12,
}

impl Dx12Adapter {
    pub(crate) fn ini(&self, data: &Path) -> io::Result<PathBuf> {
        // 将读盘的真实原因与请求的发行版一起返回，区分离线、收据损坏和正文缺失。
        self.published_ini(data).map_err(|error| io::Error::new(error.kind(), format!("ZZMIDX12 {}：{error}", self.version)))
    }

    fn published_ini(&self, data: &Path) -> io::Result<PathBuf> {
        let files = match self.id {
            AdapterId::Zzmidx12 => packages::downloaded(data, ZZMIDX12, &self.version)?,
        };
        let name = "d3dx.ini";
        // 验证受管文件的位置；会话在复制时核对同一打开句柄的摘要。
        open_record(&open_existing(&files)?, name.as_ref())?.ok_or_else(|| invalid("已下载的发行包缺少根目录 d3dx.ini。"))?;
        Ok(files.join(name))
    }

    fn valid_for(&self, source: &Source) -> bool {
        source.id == "zzmi" && stable_tag(&self.version, 'V') && hex(&self.sha256, 64)
    }
}

// Vulkan 元数据只说明验证状态，不包含任何可执行配置。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Vulkan {
    importer: VulkanImporter,
    version: String,
}

#[derive(Debug, Deserialize, Serialize)]
enum VulkanImporter {
    #[serde(rename = "efmi-vulkan")]
    EfmiVulkan,
}

impl Vulkan {
    fn valid_for(&self, source: &Source) -> bool {
        source.id == "efmi" && source.game_id.is_some() && stable_tag(&self.version, 'v')
    }
}

fn adapter(source: &Source) -> Option<&Dx12Adapter> {
    source.dx12.as_ref()?.adapter.as_ref()
}

pub(super) fn validate_source(source: &Source) -> io::Result<()> {
    if adapter(source).is_some_and(|adapter| !adapter.valid_for(source)) {
        return Err(invalid(format!("来源 {} 的 ZZMIDX12 固定版本或摘要无效。", source.id)));
    }
    if source.vulkan.as_ref().is_some_and(|vulkan| !vulkan.valid_for(source)) {
        return Err(invalid(format!("来源 {} 的 EFMI-Vulkan 状态无效。", source.id)));
    }
    Ok(())
}

// 单个条目合法还不够：游戏引用的可下载包必须存在于同一批清单中。
pub(super) fn validate_registration(sources: &[Source], ids: &HashSet<&str>) -> io::Result<()> {
    if !ids.contains(ZZMIDX12) && sources.iter().any(|source| adapter(source).is_some()) {
        return Err(invalid("已登记 ZZMIDX12 但缺少独立的发行包来源。"));
    }
    Ok(())
}
