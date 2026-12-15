//! 活动资源决定游戏、网络协议、账号和下载许可。每次操作使用一份清单快照。

mod legacy;
mod registry;
#[cfg(test)]
mod tests;

use super::{gamebanana, invalid, nexus};
use crate::server::{
    development::storage_resources,
    filesystem::{UserDirs, open_existing},
    game_install::manifest::valid_id,
    resource_version::ResourceVersion,
    task_cache,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read},
};

pub(super) use registry::{Api, RemoteSource};

const LIMIT: u64 = 1024 * 1024;
// 此版本开始要求来源声明。低版本发布清单仍用于比较和导航。
const REGISTRY_VERSION: ResourceVersion = ResourceVersion::SemVer([1, 1, 0]);

// 来源 ID 是外部声明的稳定键。任务、历史和收据在来源退役后仍可读取。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub(crate) struct Provider(String);

impl Provider {
    pub(crate) fn id(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Provider {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if valid_id(&id) && !matches!(id.as_str(), "constructor" | "__proto__" | "prototype") {
            return Ok(Self(id));
        }
        Err("Mod 来源标识无效。")
    }
}

enum Catalog {
    Registry(registry::Catalog),
    Legacy(legacy::Bookmarks),
}

#[derive(Default)]
pub(super) struct Sources {
    pub providers: Vec<RemoteSource>,
    pub websites: BTreeMap<String, String>,
    pub available: bool,
}

impl Sources {
    // 资源未更新与已更新但没有选择的游戏映射需要不同的提示。
    pub(super) fn select(&self, provider: &Provider) -> io::Result<&RemoteSource> {
        self.providers.iter().find(|source| source.id() == provider).ok_or_else(|| {
            invalid(if self.available {
                "活动资源未为此游戏登记所选 Mod 来源。"
            } else {
                "活动资源缺少 Mod 来源及能力声明。请更新资源后重试。"
            })
        })
    }
}

impl Catalog {
    // 发布预检和活动读取使用同一解析器。旧清单可提供书签，不能隐式生成账号或许可能力。
    fn load(bytes: &[u8]) -> io::Result<Self> {
        #[derive(Deserialize)]
        struct Header {
            version: ResourceVersion,
        }
        let header: Header = toml::from_slice(bytes).map_err(io::Error::other)?;
        if header.version < REGISTRY_VERSION {
            return legacy::Catalog::load(bytes).map(Self::Legacy);
        }
        registry::Catalog::load(bytes).map(Self::Registry)
    }

    // 旧格式没有账号能力，保留网页入口供用户使用。
    fn game(self, id: &str) -> Sources {
        match self {
            Self::Registry(catalog) => catalog.game(id),
            Self::Legacy(catalog) => Sources { websites: catalog.websites(id), ..Sources::default() },
        }
    }

    fn version(&self) -> ResourceVersion {
        match self {
            Self::Registry(catalog) => catalog.version,
            Self::Legacy(catalog) => catalog.version,
        }
    }
}

// 发布候选和活动文件使用同一校验，不能激活客户端无法解析的索引。
pub(crate) fn version(bytes: &[u8]) -> io::Result<ResourceVersion> {
    Catalog::load(bytes).map(|catalog| catalog.version())
}

pub(super) fn for_game(id: &str) -> io::Result<Sources> {
    if let Some(root) = storage_resources()? {
        // 开发工作树显式缺失时报告错误，不能借用正式档案中的同名源。
        let directory = root.join("Mods");
        let path = directory.join("sources.toml");
        let catalog = open_existing(&directory)
            .and_then(|dir| local(&dir))
            .map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", path.display())))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.display().to_string()))?;
        return Ok(catalog.game(id));
    }
    // 缺少本地清单表示未提供站点，不给一个不存在的清单编造版本。
    Ok(installed_catalog()?.map(|catalog| catalog.game(id)).unwrap_or_default())
}

// 没有安装目录不妨碍展示资源更新提示。权限错误仍直接报告。
fn installed_catalog() -> io::Result<Option<Catalog>> {
    let path = UserDirs::current()?.data_dir().join("resource/Mods");
    match open_existing(&path) {
        Ok(root) => local(&root),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 通过目录描述符固定普通文件，不使用内嵌回退覆盖配置错误。
fn local(root: &std::fs::File) -> io::Result<Option<Catalog>> {
    let Some(file) = task_cache::open_record(root, "sources.toml".as_ref())? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    // 上限以已读字节为准，不信任可能与读操作竞争的文件元数据。
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("Mod 来源清单超过 1 MiB。"));
    }
    Catalog::load(&bytes).map(Some)
}
