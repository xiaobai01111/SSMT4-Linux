//! 启动快照只投影已绑定游戏的导入器；独立下载条目不会启用运行时。

use super::super::packages;
use super::Overtone;
use super::{
    Dx11, Dx12, Dx12Status, PinnedRelease, ResourceVersion, Source, Sources, Vulkan, WwmiDx12Mapping, WwmiSession, artifacts, invalid,
    serialize_digest,
};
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
    #[serde(skip)]
    pub(in crate::server::migoto) loaders: Option<Vec<super::super::MigotoMode>>,
    #[serde(skip)]
    pub bunny_pin: Option<(u64, [u8; 32])>,
    pub optimize_dx11_ini: bool,
    // 只投影清单实际提供的开关，缺省仍保留导入器和已有设置。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dx11: Option<Dx11>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dx12: Option<Dx12>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dx12_status: Option<Dx12Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overtone: Option<Overtone>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wwmi_dx12: Option<WwmiDx12>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wwmi_session: Option<WwmiSession>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vulkan: Option<Vulkan>,
}

// ZIP 摘要核对缓存收据；运行时摘要核对真正交给 ReShade 的文件。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WwmiDx12 {
    pub(in crate::server::migoto) package: String,
    pub(in crate::server::migoto) version: String,
    pub(in crate::server::migoto) size: u64,
    #[serde(serialize_with = "serialize_digest")]
    pub(in crate::server::migoto) sha256: [u8; 32],
    #[serde(serialize_with = "serialize_digest")]
    runtime_sha256: [u8; 32],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::server::migoto) reshade: Option<ReShade>,
}

// 未登记托管 ReShade 时不输出这组凭据，运行端可沿用手动安装。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::server::migoto) struct ReShade {
    // 仅保留本次解析已经核准的包身份，旧快照的序列化形状保持不变。
    #[serde(skip)]
    package: &'static str,
    pub(in crate::server::migoto) version: String,
    pub(in crate::server::migoto) size: u64,
    #[serde(serialize_with = "serialize_digest")]
    pub(in crate::server::migoto) sha256: [u8; 32],
    #[serde(serialize_with = "serialize_digest")]
    runtime_sha256: [u8; 32],
}

impl ReShade {
    // 作为依赖投影时补全包来源，持久化回执仍使用旧版凭据格式。
    pub(in crate::server::migoto) fn package(&self) -> &'static str {
        self.package
    }
}

impl WwmiDx12 {
    // 安装目录中的同名旧版本不足以授权本次启动，需匹配所选发行的大小和摘要。
    pub(crate) fn files(&self, data: &Path) -> io::Result<PathBuf> {
        packages::addon_files(data, (&self.package, &self.version), (self.size, &self.sha256))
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
    fn into_dto(self, pin: &PinnedRelease, reshade: Option<&ReShade>) -> WwmiDx12 {
        WwmiDx12 {
            package: self.package,
            version: pin.version.clone(),
            size: pin.size,
            sha256: pin.sha256,
            runtime_sha256: self.runtime_sha256,
            reshade: self.reshade.and(reshade).cloned(),
        }
    }
}

// 这些固定包只在成功匹配对应游戏映射时进入启动快照。
struct Pins {
    proxies: std::collections::BTreeMap<String, PinnedRelease>,
    addons: std::collections::BTreeMap<String, PinnedRelease>,
    reshade: Option<ReShade>,
}

impl Sources {
    pub(super) fn validate_contract(&self) -> io::Result<()> {
        // 新格式明确选择托管依赖。删除包、改变版本或省略字段不能静默改用玩家的本地文件。
        let current = self.version >= Some(ResourceVersion::SemVer([1, 0, 3]));

        for source in &self.sources {
            source.validate_package(current, &self.sources)?;
            if current {
                source.validate_assets()?;
                source.validate_session()?;
            }
        }
        Ok(())
    }
}

// 同一协议下允许多个来源。先按各自 ID 收集，投影时再核对来源和发行版本。
fn collect_pins(sources: &mut [Source], kind: super::Archive) -> std::collections::BTreeMap<String, PinnedRelease> {
    sources
        .iter_mut()
        .filter(|s| super::Archive::for_id(&s.id) == kind)
        .filter_map(|s| s.pinned.take().map(|pin| (s.id.clone(), pin)))
        .collect()
}

pub(super) fn project(mut sources: Vec<Source>) -> io::Result<Vec<Importer>> {
    let addons = collect_pins(&mut sources, super::Archive::Addon);
    let proxies = collect_pins(&mut sources, super::Archive::Proxy);
    let package = artifacts::installer()?;
    let installer = sources.iter_mut().find(|s| s.id == package);
    let install_pin = installer.and_then(|source| source.pinned.take());
    // 每份受保护发行只有一个来源，但可被多个游戏引用；不按映射顺序消耗凭据。
    let pins = Pins {
        proxies,
        addons,
        reshade: install_pin.and_then(|pin| {
            Some(ReShade { package, version: pin.version, size: pin.size, sha256: pin.sha256, runtime_sha256: pin.direct?.runtime_sha256 })
        }),
    };
    // 保留清单顺序与字符串所有权，桌面和启动器看到同一份映射。
    Ok(sources.into_iter().filter_map(|source| source.into_importer(&pins)).collect())
}

// 游戏只能缩小导入器的许可范围。能力投影仍会核对各协议要求的依赖和凭据。
pub(super) fn bind_games(data: &Path, mut entries: Vec<Importer>) -> io::Result<Vec<Importer>> {
    let mut bindings = crate::server::resource_updater::game::loader_bindings(data)?;
    for entry in &mut entries {
        // 来源清单已验证一款游戏最多对应一个导入器，可直接转移清单中的列表。
        let Some(mut allowed) = bindings.remove(&entry.game_id) else { continue };
        allowed.retain(|mode| entry.loaders.as_ref().is_none_or(|ids| ids.contains(mode)));
        entry.loaders = Some(allowed);
    }
    Ok(entries)
}

impl Dx12 {
    // 旧映射可以只登记本地运行库。可下载包必须与当前代理协议和版本匹配。
    fn project(&mut self, pins: &Pins) -> Option<(u64, [u8; 32])> {
        let key = self.proxy().ok()?.to_owned();
        self.importer = Some(key.clone());
        let pin = pins.proxies.get(&key).filter(|pin| pin.version == self.version)?;
        self.package = Some(key);
        Some((pin.size, pin.sha256))
    }
}

impl Source {
    // 原版需要布局和完整附加组件。只展示 RT 状态的条目不进入这条执行路径。
    fn validate_session(&self) -> io::Result<()> {
        if self.wwmi_dx12.is_none() {
            return Ok(());
        }
        if self.wwmi_session.is_none() {
            return Err(invalid("WWMI-DX12 原版缺少 [sources.wwmi_session] 游戏布局与启动参数。"));
        }
        if !self.uses_reshade() {
            return Err(invalid("WWMI-DX12 原版缺少受管依赖 reshade。"));
        }
        Ok(())
    }

    // 资源明确引用包时，不允许其他协议的同名版本代替代理。
    fn matching_proxy(&self, package: &str, sources: &[Source]) -> io::Result<bool> {
        let Some(dx12) = self.dx12.as_ref() else { return Ok(false) };
        let proxy = sources.iter().find(|s| s.id == package).and_then(|s| s.pinned.as_ref());
        Ok(dx12.proxy()? == package && proxy.is_some_and(|pin| pin.version == dx12.version))
    }

    fn validate_package(&self, current: bool, sources: &[Source]) -> io::Result<()> {
        // 未记录包引用的旧清单可以只登记 DLL。显式引用在所有版本下都按相同规则处理。
        if current && self.dx12.is_some() && self.dx12_package.is_none() {
            return Err(invalid("ProjectBunny DX12 缺少 dx12_package。"));
        }
        if let Some(package) = &self.dx12_package
            && !self.matching_proxy(package, sources)?
        {
            return Err(invalid(format!("来源 {} 的 dx12_package 缺少匹配的后端或同版官方发行包。", self.id)));
        }
        Ok(())
    }

    fn into_importer(mut self, pins: &Pins) -> Option<Importer> {
        let game_id = self.game_id?;
        // 旧配置的 DLL 仍可使用；只有同版声明可额外显示托管包。
        let bunny_pin = self.dx12.as_mut().and_then(|dx12| dx12.project(pins));
        // 这里仅在宿主已验证依赖和唯一性后投影映射；缺失的配置不能靠展示状态补齐。
        let wwmi_dx12 = self.wwmi_dx12.and_then(|mapping| {
            let pin = pins.addons.get(&mapping.package)?;
            Some(mapping.into_dto(pin, pins.reshade.as_ref()))
        });
        let wwmi_session = wwmi_dx12.as_ref().and_then(|_| self.wwmi_session.or_else(WwmiSession::legacy));
        // 只把已核准的编译器版本和 DLL 摘要随游戏映射发给启动工作器。
        if let Some(pin) = &mut self.overtone {
            pin.compiler = self.overtone_compiler;
        }
        Some(Importer {
            id: self.id,
            loaders: self.loaders,
            name: self.name,
            repo: self.repo,
            game_id,
            bunny_pin,
            wwmi_session,
            // 未声明的清单只能生成会话配置，不授权改写用户 INI。
            optimize_dx11_ini: self.optimize_dx11_ini.unwrap_or(false),
            dx11: self.dx11,
            dx12: self.dx12,
            dx12_status: self.dx12_status,
            overtone: self.overtone,
            wwmi_dx12,
            vulkan: self.vulkan,
        })
    }
}
