//! 清单在资源锁内取自同一交付单；下载器只认识冻结后的成员，不认识上游清单语法。

mod actions;
mod blocks;
mod catalog;
mod import;
mod journal;
mod patcher_pak;
mod paths;
mod sophon;
#[cfg(test)]
mod tests;
mod validate;

use super::prefix_launcher::PrefixLauncher;
use crate::server::resource_updater::game::{InstallSource, ReleaseNames};
pub(crate) use blocks::{ChunkBlock, ChunkFile, SophonComponent};
pub(crate) use import::{import_entry, validate_import_entry, validate_import_path};
pub(crate) use patcher_pak::Pak;
pub(super) use patcher_pak::{PakMember, loose_files};
pub(crate) use paths::{component_key, validate_folder, validate_path};
use serde::{Deserialize, Serialize};
use std::{fmt, io};
pub(crate) use validate::{hex, labels, source_url, valid_choice, valid_id};

fn invalid(message: impl fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

/// 渠道和画质一起构成选择键，version 只供展示和核对，不作为替代键。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Choice {
    pub channel: String,
    pub quality: String,
    pub version: String,
}

impl Choice {
    fn key(&self) -> (&str, &str) {
        (&self.channel, &self.quality)
    }
}

/// 只有发布项或已验证来源明确指向的组合才可作为默认值。
#[derive(Debug, Serialize)]
pub(crate) struct Options {
    pub folder: String,
    pub revision: String,
    pub releases: Vec<Choice>,
    pub default: Option<Choice>,
    // 展示名称随同一份资源修订返回；任务的渠道与画质键仍由发布索引决定。
    pub names: ReleaseNames,
}

/// MD5 仅能证明完整文件，不能作为下载器的 SHA-256 分块证据。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Hash {
    Sha256(String),
    Md5(String),
}

/// 一个成员可有多个同内容镜像，但每个分卷必须有自己独立的成员序号。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Asset {
    pub path: String,
    pub urls: Vec<String>,
    pub size: u64,
    pub hash: Hash,
}

/// 这是允许的实际归档格式，不是根据文件名推断出的扩展名。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ArchiveFormat {
    Zip,
    #[serde(rename = "7z")]
    SevenZip,
    Rar5,
    Tar,
}

/// 空结构而非单元变体令 serde 对 files 也拒绝额外动作字段。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub(crate) enum Install {
    Files {},
    Installer {
        setup: String,
        // 摘要绑定安装器产物入口；下载的安装器自身仍使用资产摘要。
        entry_sha256: String,
        // C: 默认安装与 G: 自选目录使用同一产物摘要；路径本身只由渠道配置提供。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix_entry: Option<String>,
    },
    Archive {
        format: ArchiveFormat,
        parts: Vec<String>,
        root: String,
        unpacked_bytes: u64,
        setup: Option<String>,
        entry_sha256: Option<String>,
    },
    // 发行项只引用同包中的官方索引，冻结日志只保存展开后的块与文件对应关系。
    Sophon {
        components: Vec<SophonComponent>,
    },
    Blocks {
        files: Vec<ChunkFile>,
        unpacked_bytes: u64,
    },
    PatcherPak {
        packs: Vec<Pak>,
        unpacked_bytes: u64,
    },
}

impl Install {
    pub(crate) fn prefix_entry(&self) -> Option<&str> {
        match self {
            Self::Installer { prefix_entry, .. } => prefix_entry.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn unpacked_bytes(&self) -> Option<u64> {
        match self {
            Self::Archive { unpacked_bytes, .. } | Self::Blocks { unpacked_bytes, .. } | Self::PatcherPak { unpacked_bytes, .. } => {
                Some(*unpacked_bytes)
            }
            _ => None,
        }
    }
}

/// 顺序化后的完整任务输入：恢复和安装都不再查询来源服务器。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Plan {
    pub game_id: String,
    pub folder: String,
    pub revision: String,
    // 离线启动使用安装时已知的必需前置；旧冻结计划可缺少此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_launcher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_launcher: Option<PrefixLauncher>,
    pub channel: String,
    pub quality: String,
    pub version: String,
    // 启动入口是最终本体的相对路径；归档卷与向导可能使用其他路径。
    pub entry: String,
    pub assets: Vec<Asset>,
    pub install: Install,
    // 仅包含唯一成员的总长，续传或换源不能膨胀父任务进度。
    pub total_size: u64,
    // 摘要绑定由同一交付单和索引共同确认的目标原始字节。
    pub target_sha256: String,
}

fn references(source: &InstallSource, game_id: &str) -> io::Result<Vec<catalog::Reference>> {
    // 索引显示前先证明其每个目标存在于同一交付单，避免列出无法接单的选项。
    catalog::index(&source.catalog()?, game_id, |path, sha| source.check_target(path, sha))
}

/// 给库页的只读视图。不分配任务号，不为仅有展示元数据的游戏制造安装选项。
pub(crate) fn options(source: InstallSource, game_id: &str) -> io::Result<Options> {
    // 仅新任务保留 cache；原冻结计划和旧安装的同名正文仍可读取。
    if source.folder.eq_ignore_ascii_case("cache") {
        return Err(invalid("游戏文件夹 cache 是安装元数据保留名称"));
    }
    let releases: Vec<_> = references(&source, game_id)?.into_iter().map(|r| r.selection).collect();
    // 不伪造默认项。默认键不存在且多于一条时，界面必须展示实际选项。
    let default = if releases.len() == 1 {
        releases.first()
    } else {
        releases.iter().find(|r| r.channel == source.default_channel && r.quality == source.default_quality)
    }
    .cloned();
    Ok(Options { folder: source.folder, revision: source.revision, releases, default, names: source.names })
}

fn target_media(source: &InstallSource, target: catalog::Target) -> io::Result<(String, Vec<Asset>, Install)> {
    let catalog::Target { entry, assets, install, .. } = target;
    if matches!(install, Install::Blocks { .. }) {
        return Err(invalid("发布目标不能直接声明冻结块编号"));
    }
    let Install::Sophon { components } = install else {
        return Ok((entry, assets, install));
    };
    // 此模式全部下载对象均来自编译后的官方索引，不另接受任意附带成员。
    if !assets.is_empty() {
        return Err(invalid("Sophon 目标不得附带单独的下载成员"));
    }
    let (assets, files) = sophon::compile(components, |path| source.sophon(path))?;
    let unpacked_bytes = blocks::unpacked_bytes(&files)?;
    Ok((entry, assets, Install::Blocks { files, unpacked_bytes }))
}

/// 接单时记录的资源修订是工人唯一允许打开的版本，不能自动升级到新目标。
pub(crate) fn freeze(game_id: &str, key: (&str, &str), revision: &str) -> io::Result<Plan> {
    let mut source = InstallSource::for_game(game_id)?;
    if source.revision != revision {
        return Err(invalid("游戏资源已更新，请重新选择发布项"));
    }
    let reference =
        references(&source, game_id)?.into_iter().find(|r| r.selection.key() == key).ok_or_else(|| invalid("所选渠道或画质未发布"))?;
    // 目标原字节、游戏标识和选项标签都必须对应该索引引用。
    let target = catalog::target(&source.target(&reference.path, &reference.sha256)?, game_id, &reference.selection)?;
    let (entry, assets, install) = target_media(&source, target)?;
    // 此时所有输入均在内存中，锁不延续到冻结日志写入、联网或安装。
    let required_launcher = std::mem::take(&mut source.rules).required_launcher(&reference.selection)?;
    let prefix_launcher = source.prefix_launcher(&reference.selection.channel).flatten().cloned();
    let (folder, revision) = source.into_identity();
    let mut plan = Plan {
        game_id: game_id.to_owned(),
        folder,
        revision,
        required_launcher,
        prefix_launcher,
        channel: reference.selection.channel,
        quality: reference.selection.quality,
        version: reference.selection.version,
        entry,
        assets,
        install,
        target_sha256: reference.sha256,
        total_size: 0,
    };
    plan.normalize()?;
    Ok(plan)
}
