//! 启动快照只投影已绑定游戏的导入器；独立下载条目不会启用运行时。

use super::super::packages;
use super::{Dx12, Dx12Status, PROJECT_BUNNY, PinnedRelease, RESHADE_ADDON, Source, Vulkan, WWMI_DX12, WwmiDx12Mapping, serialize_digest};
use serde::Serialize;
use std::{
    io,
    path::{Path, PathBuf},
};

/// 只有带游戏 ID 的来源进入设置快照和启动路径。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Importer {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub game_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dx12: Option<Dx12>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dx12_status: Option<Dx12Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wwmi_dx12: Option<WwmiDx12>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vulkan: Option<Vulkan>,
}

// ZIP 摘要核对缓存收据；运行时摘要核对真正交给 ReShade 的文件。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WwmiDx12 {
    package: &'static str,
    version: String,
    size: u64,
    #[serde(serialize_with = "serialize_digest")]
    sha256: [u8; 32],
    #[serde(serialize_with = "serialize_digest")]
    runtime_sha256: [u8; 32],
    #[serde(skip_serializing_if = "Option::is_none")]
    reshade: Option<ReShade>,
}

// 未登记托管 ReShade 时不输出这组凭据，运行端可沿用手动安装。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReShade {
    version: String,
    size: u64,
    #[serde(serialize_with = "serialize_digest")]
    sha256: [u8; 32],
    #[serde(serialize_with = "serialize_digest")]
    runtime_sha256: [u8; 32],
}

impl WwmiDx12 {
    // 安装目录中的同名旧版本不足以授权本次启动，需匹配所选发行的大小和摘要。
    pub(crate) fn files(&self, data: &Path) -> io::Result<PathBuf> {
        packages::wwmi_dx12_files(data, &self.version, (self.size, &self.sha256))
            .map_err(|error| io::Error::new(error.kind(), format!("WWMI-DX12 {}：{error}", self.version)))
    }

    pub(crate) fn reshade_library(&self, data: &Path) -> Option<io::Result<PathBuf>> {
        let reshade = self.reshade.as_ref()?;
        Some(
            packages::reshade_library(data, &reshade.version, (reshade.size, &reshade.sha256))
                .map_err(|error| io::Error::new(error.kind(), format!("ReShade 完整版 {}：{error}", reshade.version))),
        )
    }
}

impl WwmiDx12Mapping {
    // 清单独立声明运行时摘要，投影仍从官方发行包取得 ZIP 的身份。
    fn into_dto(self, pin: PinnedRelease, reshade: &mut Option<ReShade>) -> WwmiDx12 {
        WwmiDx12 {
            package: WWMI_DX12,
            version: pin.version,
            size: pin.size,
            sha256: pin.sha256,
            runtime_sha256: self.runtime_sha256,
            reshade: self.reshade.and_then(|_| reshade.take()),
        }
    }
}

// 这些固定包只在成功匹配对应游戏映射时进入启动快照。
struct Pins {
    bunny_tag: Option<String>,
    wwmi: Option<PinnedRelease>,
    reshade: Option<ReShade>,
}

pub(super) fn project(mut sources: Vec<Source>) -> Vec<Importer> {
    let mut take_pin = |id| sources.iter_mut().find(|source| source.id == id).and_then(|source| source.pinned.take());
    // 将通用资源库的凭据移入投影，不复制摘要或版本字符串。
    let mut pins = Pins {
        bunny_tag: take_pin(PROJECT_BUNNY).map(|pin| pin.version),
        wwmi: take_pin(WWMI_DX12),
        reshade: take_pin(RESHADE_ADDON).and_then(|pin| {
            Some(ReShade { version: pin.version, size: pin.size, sha256: pin.sha256, runtime_sha256: pin.direct?.runtime_sha256 })
        }),
    };
    // 保留清单顺序与字符串所有权，桌面和启动器看到同一份映射。
    sources.into_iter().filter_map(|source| source.into_importer(&mut pins)).collect()
}

impl Source {
    fn into_importer(mut self, pins: &mut Pins) -> Option<Importer> {
        let game_id = self.game_id?;
        // 旧配置的 DLL 仍可使用；只有同版声明可额外显示托管包。
        if let Some(dx12) = &mut self.dx12 {
            dx12.package = pins.bunny_tag.as_deref().filter(|tag| *tag == dx12.version.as_str()).map(|_| PROJECT_BUNNY);
        }
        // 其他游戏条目不会消耗独立的原版固定包。
        let wwmi_dx12 = self.wwmi_dx12.and_then(|mapping| pins.wwmi.take().map(|pin| mapping.into_dto(pin, &mut pins.reshade)));
        Some(Importer {
            id: self.id,
            name: self.name,
            repo: self.repo,
            game_id,
            dx12: self.dx12,
            dx12_status: self.dx12_status,
            wwmi_dx12,
            vulkan: self.vulkan,
        })
    }
}
