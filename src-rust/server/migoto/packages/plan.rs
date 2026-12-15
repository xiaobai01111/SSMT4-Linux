//! 任务冻结来源、标签、附件和下载模板；旧记录按原版协议恢复，不读取活动来源。

use super::super::sources::{
    Archive, attachment, compiler, direct_name, frozen_tag, legacy, official_asset, official_reshade, overtone, pinned_package,
    reject_alias, reshade_origin, valid_pinned_release, valid_repo,
};
#[cfg(test)]
use super::LIBRARY;
use super::{MANIFEST, MANIFEST_LIMIT, ZIP_LIMIT, artifacts, direct_library, invalid, valid_tag};
use crate::server::{
    download::{DownloadSpec, hash_span},
    game_install::manifest::valid_id,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Seek},
    path::PathBuf,
};

/// 一个版本任务的持久快照；活动清单更新后不再重新选择附件。
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackagePlan {
    pub(super) source: String,
    pub(super) repo: String,
    pub(super) version: String,
    pub(super) published_at: String,
    // 沿用原有序列化字段。分件运行库记录总大小和整组身份，不对应单个传输。
    pub(super) zip: Attachment,
    pub(super) manifest: Option<Attachment>,
    // 省略才能保持旧记录序列化字节及其任务摘要不变。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) download_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) runtime_sha256: Option<[u8; 32]>,
    // 普通 ZIP 采用去前缀的版本名时，冻结实际匹配的模板以便离线复核。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) asset_pattern: Option<String>,
}

/// 保留上游声明的长度；旧版附件允许没有摘要。
#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Attachment {
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) sha256: Option<[u8; 32]>,
}

impl Attachment {
    fn valid_zip(&self, tag: &str) -> bool {
        // 按活动清单的 {tag}.zip 名称预算校验，禁止 URL 保留分隔符和转义。
        (1..=ZIP_LIMIT).contains(&self.size)
            && self.name.len() <= tag.len() + 127
            && self.name.strip_suffix(".zip").is_some_and(|stem| stem.contains(tag))
            && self.name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
    }

    /// 校验已打开的下载句柄，避免另一次路径查找改变发布对象。
    pub(super) fn check_length(&self, file: &File) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != self.size {
            return Err(invalid(format!("{} 的下载长度不符或不是普通文件。", self.name)));
        }
        Ok(())
    }
}

impl PackagePlan {
    // 固定单文件的协议不允许回退到通用 ZIP 解包，即使运行时摘要意外缺失。
    pub(super) fn runtime_library(&self) -> io::Result<Option<(&'static str, &[u8; 32])>> {
        let Some(name) = direct_library(&self.source)? else { return Ok(None) };
        self.runtime_sha256.as_ref().map(|hash| Some((name, hash))).ok_or_else(|| invalid("固定发行计划缺少运行库摘要。"))
    }

    // 比较固定附件本身的身份；标签已由缓存或入队方核对。
    pub(in crate::server::migoto) fn pinned_installer(&self) -> Option<(u64, &[u8; 32])> {
        self.zip.sha256.as_ref().filter(|_| pinned_package(&self.source)).map(|digest| (self.zip.size, digest))
    }

    /// 冻结附件在活动来源更新后仍归属于原任务；恢复时验证任务身份及字段边界。
    pub(crate) fn validate(&self, source: &str, version: &str) -> io::Result<()> {
        if (self.source.as_str(), self.version.as_str()) != (source, version) || !valid_id(source) || !valid_tag(version) {
            return Err(invalid("3DMigoto 发行计划的来源、标签或 ZIP 附件无效。"));
        }
        if source == artifacts::native()? {
            return (self == &Self::overtone(version)?).then_some(()).ok_or_else(overtone::unknown);
        }
        if source == artifacts::compiler()? {
            let pin = compiler::release(version)?;
            let expected = super::pinned_plan(compiler::source(version)?, pin)?;
            return (self == &expected).then_some(()).ok_or_else(compiler::unknown);
        }
        if source == artifacts::installer()? {
            return self.validate_reshade();
        }
        self.validate_archive(source, version)
    }

    // ZIP 严格依据仓库模板复核。独立运行库和直接安装器在进入该分支前处理。
    fn validate_archive(&self, source: &str, version: &str) -> io::Result<()> {
        // 公共库必须带独立签名。加载器登记缺失时不得按普通包放行。
        super::super::registry::validate()?;
        let attachment_tag = frozen_tag((source, version), (&self.zip.name, self.asset_pattern.as_deref()))?;
        if !valid_repo(&self.repo) || !self.zip.valid_zip(attachment_tag) || self.runtime_sha256.is_some() {
            return Err(invalid("3DMigoto 发行计划的来源、标签或 ZIP 附件无效。"));
        }
        self.validate_origin()?;
        match (Archive::for_id(source) == Archive::Library, &self.manifest) {
            (false, None) => Ok(()),
            (true, Some(member)) if member.name == MANIFEST && (1..=MANIFEST_LIMIT).contains(&member.size) => Ok(()),
            _ => Err(invalid("3DMigoto 发行计划的独立签名清单无效。")),
        }
    }

    // 直接安装器没有仓库或独立清单，完整安装器与抽出的 DLL 分别核对摘要。
    fn validate_reshade(&self) -> io::Result<()> {
        let (Some(url), Some(installer), Some(runtime)) = (&self.download_url, &self.zip.sha256, &self.runtime_sha256) else {
            return Err(reshade_origin());
        };
        if !self.repo.is_empty()
            || self.asset_pattern.is_some()
            || self.manifest.is_some()
            || !valid_pinned_release(&self.source, (&self.version, self.zip.size, &self.published_at))
            || direct_name(url)? != self.zip.name
        {
            return Err(reshade_origin());
        }
        official_reshade((url, runtime), (&self.version, self.zip.size, installer))
    }

    // 冻结记录即使不再查询活动清单，也不能改用任意地址或伪造受管包元数据。
    fn validate_origin(&self) -> io::Result<()> {
        let template = self.template()?;
        attachment(template, (&self.repo, &self.version), &self.zip.name)?;
        if pinned_package(&self.source) {
            if self.zip.sha256.is_none() || !valid_pinned_release(&self.source, (&self.version, self.zip.size, &self.published_at)) {
                return Err(invalid("发行计划不符合固定的官方 ZIP。"));
            }
        } else if !Archive::for_id(&self.source).protected() {
            return reject_alias(&self.repo);
        }
        official_asset((&self.source, &self.repo), template, (&self.zip.name, &self.version))
    }

    fn template(&self) -> io::Result<&str> {
        match self.download_url.as_deref() {
            Some(url) => Ok(url),
            None if self.asset_pattern.is_some() => Err(invalid("使用版本模板的发行计划缺少下载地址。")),
            // 仅此早期冻结格式未记录模板；来源、仓库、标签和附件仍由计划摘要及校验绑定。
            None => Ok(&legacy()?.download_url),
        }
    }

    // 子任务只能落在已校验的单个叶名下，分件顺序与发行记录和运行时校验共用。
    pub(in crate::server::migoto) fn leaf(&self, index: usize) -> io::Result<&'static str> {
        if self.source == artifacts::native()? {
            return artifacts::files()?.get(index).copied().ok_or_else(overtone::unknown);
        }
        match index {
            0 => Ok("archive.zip"),
            1 if self.manifest.is_some() => Ok(MANIFEST),
            _ => Err(invalid("3DMigoto 附件编号无效。")),
        }
    }

    pub(crate) fn members(&self) -> usize {
        // 账本为已核验的分件协议预留三个连续编号，普通归档可额外携带独立签名。
        if artifacts::is_native(&self.source) { 3 } else { 1 + usize::from(self.manifest.is_some()) }
    }

    /// 任务进度统计全部附件的传输字节，不计解包后的体积。
    pub(crate) fn total(&self) -> u64 {
        self.zip.size.saturating_add(self.manifest.as_ref().map_or(0, |member| member.size))
    }

    // 成员编号随任务持久化，恢复后必须仍指向同一个附件。
    pub(super) fn member(&self, index: usize) -> io::Result<Attachment> {
        if self.source == artifacts::native()? {
            let name = self.leaf(index)?;
            let release = overtone::release(&self.version)?;
            let item = release.members()[index];
            return Ok(Attachment { name: name.into(), size: item.size, sha256: Some(item.sha256) });
        }
        match index {
            0 => Some(&self.zip),
            1 => self.manifest.as_ref(),
            _ => None,
        }
        .cloned()
        .ok_or_else(|| invalid("3DMigoto 附件编号无效。"))
    }

    /// 仅在计划字段复核后拼出官方地址，不接受上游提供的链接。
    pub(crate) fn spec(&self, index: usize, target: PathBuf) -> io::Result<DownloadSpec> {
        self.validate(&self.source, &self.version)?;
        let member = self.member(index)?;
        // 直接附件和分件运行库各有独立授权，不取活动清单中的模板。
        let url = if artifacts::is_native(&self.source) {
            overtone::release(&self.version)?.url(index)?
        } else if direct_library(&self.source)?.is_some() {
            self.template()?.to_owned()
        } else {
            attachment(self.template()?, (&self.repo, &self.version), &member.name)?.into()
        };
        Ok(DownloadSpec {
            sources: vec![url],
            target,
            expected_length: Some(member.size),
            sha256: member.sha256,
            md5: None,
            source_range: None,
            launcher_installer: false,
            chunks: None,
            connections: None,
            bytes_per_second: None,
        })
    }

    /// 重新打开已下载附件后，对将发布的同一个句柄复核，不重新解析路径。
    pub(crate) fn verify(&self, index: usize, file: &mut File) -> io::Result<()> {
        let member = self.member(index)?;
        member.check_length(file)?;
        if let Some(expected) = member.sha256 {
            let actual = hash_span(file, 0..member.size, &|| false)?;
            if actual != expected {
                let origin = if artifacts::is_installer(&self.source) { "官方安装器" } else { "GitHub" };
                return Err(invalid(format!("{} 的 {origin} SHA-256 不匹配。", member.name)));
            }
            // 摘要只覆盖冻结长度，复核末尾未在哈希期间增长。
            member.check_length(file)?;
        }
        file.rewind()
    }
}

#[cfg(test)]
mod tests;
