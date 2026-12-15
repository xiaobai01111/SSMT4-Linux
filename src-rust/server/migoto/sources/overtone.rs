//! 资源映射选择一个已签名的版本，队列、离线缓存与部署共用三件套身份。

use super::{
    PackageSource, PinnedRelease, Source, Sources, artifacts, catalog, compiler, invalid, pinned_sha256, valid_pinned_release,
    valid_renderer_argument,
};
use crate::checksum::hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;

// 测试保留旧任务中的文件名顺序，用于检测新声明是否破坏已经发布的缓存身份。
#[cfg(test)]
pub(in crate::server::migoto) const ID: &str = "overtone";
#[cfg(test)]
pub(in crate::server::migoto) const FILES: [&str; 3] = ["overtone-dxgi.dll", "overtone-d3d12.dll", "overtone-start.dll"];

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
// 字段顺序由宿主固定，大小和摘要与 GitHub 的独立发行附件一一对应。
pub(in crate::server::migoto) struct Member {
    pub size: u64,
    #[serde(deserialize_with = "pinned_sha256")]
    pub sha256: [u8; 32],
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct Release {
    pub(super) version: String,
    published_at: String,
    release_url: String,
    dxgi: Member,
    d3d12: Member,
    start: Member,
}

pub(in crate::server::migoto) fn unknown() -> io::Error {
    invalid("Overtone 版本、来源或附件与签名发行记录不符。")
}

pub(in crate::server::migoto) fn release(version: &str) -> io::Result<Release> {
    catalog::with_policy(|policy| find(policy, version).cloned())
}

pub(super) fn find<'a>(policy: &'a Sources, version: &str) -> io::Result<&'a Release> {
    let mut rows = policy.overtone_releases.iter().filter(|row| row.version == version);
    let row = rows.next().ok_or_else(unknown)?;
    if rows.next().is_some() || !row.valid()? {
        return Err(unknown());
    }
    Ok(row)
}

impl Release {
    pub(in crate::server::migoto) fn members(&self) -> [&Member; 3] {
        [&self.dxgi, &self.d3d12, &self.start]
    }

    // 先排除溢出和空成员，再应用固定包的版本、时间与总量上限。
    pub(super) fn valid(&self) -> io::Result<bool> {
        let id = artifacts::native()?;
        let size = self.members().iter().try_fold(0u64, |total, member| total.checked_add(member.size));
        // 标签形状与已发布附件兼容，其前缀只由随包信任声明决定。
        let tag_prefix = catalog::native_release_tag_prefix()?;
        Ok(size.is_some_and(|size| valid_pinned_release(id, (&self.version, size, &self.published_at)))
            && self.members().iter().all(|m| m.size != 0)
            && self.release_url.starts_with("https://")
            && self.release_url.ends_with(&format!("/releases/tag/{tag_prefix}{}", self.version)))
    }

    pub(in crate::server::migoto) fn url(&self, index: usize) -> io::Result<String> {
        // 不接受来自活动资源、任务日志或发行 API 的下载地址。
        // 声明只提供经过校验的单层名称。域名与发行标签仍来自验签后的原始正文。
        let name = artifacts::files()?.get(index).copied().ok_or_else(unknown)?;
        Ok(format!("{}/{name}", self.release_url.replace("/releases/tag/", "/releases/download/")))
    }

    // 活动选择和队列恢复都使用相同的标准形式，额外模板也会导致比对失败。
    pub(super) fn source(&self) -> io::Result<PackageSource> {
        // 缺失文件顺序或来源身份时，整个快照都不能写入持久队列。
        Ok(PackageSource {
            id: artifacts::native()?.into(),
            repo: String::new(),
            patterns: Vec::new(),
            pinned: Some(self.pin()?),
            urls: None,
        })
    }

    pub(in crate::server::migoto) fn pin(&self) -> io::Result<PinnedRelease> {
        // 收据绑定整组文件。各成员仍按自己的官方 SHA-256 独立传输与复核。
        let mut digest = Sha256::new();
        let mut size = 0u64;
        // 子传输和旧缓存身份都按声明的成员顺序生成，不按下载完成顺序或字典序重排。
        for (name, member) in artifacts::files()?.into_iter().zip(self.members()) {
            digest.update(name);
            digest.update(member.size.to_le_bytes());
            digest.update(member.sha256);
            size = size.checked_add(member.size).ok_or_else(unknown)?;
        }
        Ok(PinnedRelease {
            version: self.version.clone(),
            size,
            sha256: digest.finalize().into(),
            published_at: self.published_at.clone(),
            direct: None,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all(serialize = "camelCase"))]
pub(crate) struct Overtone {
    pub(in crate::server::migoto) version: String,
    release_url: String,
    pub(super) argument: String,
    game: String,
    pub(in crate::server::migoto) library: String,
    dxgi_sha256: String,
    d3d12_sha256: String,
    start_sha256: String,
    // 独立的资源登记在导入器投影时合并。旧清单仍可读取和撤销部署。
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub(in crate::server::migoto) compiler: Option<compiler::Compiler>,
}

impl Overtone {
    fn valid(&self) -> bool {
        valid_binding(&self.game, &self.library, &self.argument)
    }
}

pub(in crate::server::migoto) fn valid_binding(game: &str, library: &str, argument: &str) -> bool {
    // game 用作 INI 节名，library 是单层 Windows 目录名。
    let word = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_');
    let game = (1..=64).contains(&game.len()) && game.bytes().all(word);
    let library = (1..=128).contains(&library.len()) && library.trim() == library && library.bytes().all(|c| word(c) || c == b' ');
    game && library && valid_renderer_argument(argument)
}

impl Overtone {
    // 只改写发行字段。游戏标识、启动参数和库名仍来自游戏绑定。
    pub(super) fn select(&mut self, row: &Release) {
        self.version.clone_from(&row.version);
        self.release_url.clone_from(&row.release_url);
        [self.dxgi_sha256, self.d3d12_sha256, self.start_sha256] = row.members().map(|member| hex(member.sha256));
    }

    // 启动工作器要独立复核每个 DLL，因此活动清单中的运行时摘要也必须逐项匹配。
    pub(in crate::server::migoto) fn pin(&self) -> io::Result<PinnedRelease> {
        self.checked_pin(&release(&self.version)?)
    }

    fn checked_pin(&self, row: &Release) -> io::Result<PinnedRelease> {
        let hashes = [&self.dxgi_sha256, &self.d3d12_sha256, &self.start_sha256];
        if row.release_url != self.release_url || hashes.iter().zip(row.members()).any(|(digest, m)| **digest != hex(m.sha256)) {
            return Err(unknown());
        }
        row.pin()
    }
}

pub(super) fn package(sources: &[Source]) -> io::Result<PackageSource> {
    let mut entries = sources.iter().filter_map(|source| source.overtone.as_ref());
    let active = entries.next().ok_or_else(unknown)?;
    // 一个来源只能对应一个活动版本，不能按清单行号决定下载内容。
    if entries.any(|item| item.version != active.version) {
        return Err(unknown());
    }
    release(&active.version)?.source()
}

pub(super) fn validate(source: &Source, policy: &Sources) -> io::Result<()> {
    // 保留合成包标识，避免一般 ZIP 来源占用其缓存或任务编号。
    if source.id == artifacts::native()? {
        return Err(unknown());
    }
    compiler::validate(source, policy)?;
    let Some(pin) = &source.overtone else { return Ok(()) };
    // 旧 RT 登记不授予运行资格，独立的 WWMI-DX12 原版可以保留。
    if source.game_id.is_none() || source.dx12_status.is_some() || source.dx12.is_some() || source.vulkan.is_some() || !pin.valid() {
        return Err(invalid(format!("来源 {} 的 Overtone 游戏映射、版本或文件摘要无效。", source.id)));
    }
    pin.checked_pin(find(policy, &pin.version)?).map(|_| ())
}
