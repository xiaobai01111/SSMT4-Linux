//! 冻结计划只持有 GitHub 仓库和附件的受限字段，不保存 URL 或本地路径。

use super::{LIBRARY, MANIFEST, MANIFEST_LIMIT, ZIP_LIMIT, invalid, valid_tag};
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
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackagePlan {
    pub(super) source: String,
    pub(super) repo: String,
    pub(super) version: String,
    pub(super) published_at: String,
    pub(super) zip: Attachment,
    pub(super) manifest: Option<Attachment>,
}

/// 保留上游声明的长度；旧版附件允许没有摘要。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attachment {
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) sha256: Option<[u8; 32]>,
}

fn valid_repo(repo: &str) -> bool {
    // 恢复不重读活动来源；沿用来源清单对 GitHub owner/name 的两段约束。
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    [owner, name]
        .into_iter()
        .all(|part| !matches!(part, "" | "." | "..") && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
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
    /// 冻结附件在活动来源更新后仍归属于原任务；恢复时验证任务身份及字段边界。
    pub(crate) fn validate(&self, source: &str, version: &str) -> io::Result<()> {
        if self.source != source
            || self.version != version
            || !valid_id(source)
            || !valid_tag(version)
            || !valid_repo(&self.repo)
            || !self.zip.valid_zip(version)
        {
            return Err(invalid("3DMigoto 发行计划的来源、标签或 ZIP 附件无效。"));
        }
        match (source == LIBRARY, &self.manifest) {
            (false, None) => Ok(()),
            (true, Some(member)) if member.name == MANIFEST && (1..=MANIFEST_LIMIT).contains(&member.size) => Ok(()),
            _ => Err(invalid("3DMigoto 发行计划的独立签名清单无效。")),
        }
    }

    /// ZIP 总在首位；需要独立清单的库还有一个传输成员。
    pub(crate) fn members(&self) -> usize {
        1 + usize::from(self.manifest.is_some())
    }

    /// 任务进度统计全部附件的传输字节，不计解包后的体积。
    pub(crate) fn total(&self) -> u64 {
        self.zip.size.saturating_add(self.manifest.as_ref().map_or(0, |member| member.size))
    }

    // 成员编号随任务持久化，恢复后必须仍指向同一个附件。
    fn member(&self, index: usize) -> io::Result<&Attachment> {
        match index {
            0 => Some(&self.zip),
            1 => self.manifest.as_ref(),
            _ => None,
        }
        .ok_or_else(|| invalid("3DMigoto 附件编号无效。"))
    }

    /// 仅在计划字段复核后拼出官方地址，不接受上游提供的链接。
    pub(crate) fn spec(&self, index: usize, target: PathBuf) -> io::Result<DownloadSpec> {
        self.validate(&self.source, &self.version)?;
        let member = self.member(index)?;
        let (repo, tag, name) = (&self.repo, &self.version, &member.name);
        Ok(DownloadSpec {
            sources: vec![format!("https://github.com/{repo}/releases/download/{tag}/{name}")],
            target,
            expected_length: Some(member.size),
            sha256: member.sha256,
            md5: None,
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
                return Err(invalid(format!("{} 的 GitHub SHA-256 不匹配。", member.name)));
            }
            // 摘要只覆盖冻结长度，复核末尾未在哈希期间增长。
            member.check_length(file)?;
        }
        file.rewind()
    }
}

#[cfg(test)]
mod tests;
