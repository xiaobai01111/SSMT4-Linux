//! 活动资源决定游戏、网络端点和下载主机。网页书签只用于导航。
//! 单次操作读取一份固定的清单，不混用同步前后的配置。

use super::{gamebanana, invalid, nexus};
use crate::server::resource_version::ResourceVersion;
use crate::server::{
    filesystem::{UserDirs, open_existing},
    source_catalog, task_cache,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read},
};

const LIMIT: u64 = 1024 * 1024;

// 版本参与更新器的账本判定，而不是任意动态站点协议的版本。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: ResourceVersion,
    games: BTreeMap<String, Sites>,
    gamebanana: Option<gamebanana::Config>,
    nexus: Option<nexus::Config>,
    nexus_account_url: Option<String>,
}

// ID 只用于 IPC 路由；实际配置和游戏标识都从对应的 TOML 表解析。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Provider {
    GameBanana,
    Nexus,
}

impl Provider {
    // 收据使用稳定的来源标签，不能跟随显示名称或资源 URL 变化。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::GameBanana => "gamebanana",
            Self::Nexus => "nexus",
        }
    }
}

// 缺少某个站点映射意味着游戏不在该站点的受管下载范围。
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sites {
    gamebanana: Option<u64>,
    nexus: Option<String>,
    #[serde(default)]
    websites: BTreeMap<String, String>,
}

// 解构后只保留本次所选游戏，网络层不会读取其他游戏的映射。
#[derive(Default)]
pub(super) struct Sources {
    pub gamebanana: Option<(gamebanana::Config, u64)>,
    pub nexus: Option<(nexus::Config, String)>,
    pub websites: BTreeMap<String, String>,
    pub available: bool,
    pub nexus_account_url: Option<String>,
}

// 解析一次选择，后续操作只会接触当前站点及关联的游戏编号。
pub(super) enum Source {
    GameBanana(gamebanana::Config, u64),
    Nexus(nexus::Config, String),
}

impl Sources {
    pub(super) fn select(self, provider: Provider) -> io::Result<Source> {
        let source = match provider {
            Provider::GameBanana => self.gamebanana.map(|(config, game)| Source::GameBanana(config, game)),
            Provider::Nexus => self.nexus.map(|(config, game)| Source::Nexus(config, game)),
        };
        source.ok_or_else(|| invalid("此游戏没有登记该 Mod 来源，请检查活动资源。"))
    }
}

impl Catalog {
    // 同一反序列化入口覆盖发布预检和运行时读取，避免源清单可写却不可用。
    fn load(bytes: &[u8]) -> io::Result<Self> {
        let catalog: Self = toml::from_slice(bytes).map_err(io::Error::other)?;
        catalog.validate()?;
        Ok(catalog)
    }

    // 三段式 1.0.0 重置发行序列，不会恢复只有书签的整数 1 协议。
    fn provides_endpoints(&self) -> bool {
        self.version > ResourceVersion::Legacy(1)
    }

    fn validate(&self) -> io::Result<()> {
        if self.version == ResourceVersion::Legacy(0) {
            return Err(invalid("Mod 来源清单版本无效。"));
        }
        if let Some(config) = &self.gamebanana {
            config.validate()?;
        }
        if let Some(config) = &self.nexus {
            config.validate()?;
        }
        self.nexus_account_url.as_deref().map(source_catalog::https).transpose()?;
        for sites in self.games.values() {
            sites.validate()?;
            self.validate_mapping(sites)?;
        }
        Ok(())
    }

    // 新结构不能仅携带数字 ID，需能解析为完整的应用内来源。
    fn validate_mapping(&self, sites: &Sites) -> io::Result<()> {
        if self.provides_endpoints() && sites.gamebanana.is_some() && self.gamebanana.is_none() {
            return Err(invalid("GameBanana 游戏映射没有对应的来源配置。"));
        }
        if sites.nexus.is_some() && (self.nexus.is_none() || self.nexus_account_url.is_none()) {
            return Err(invalid("Nexus Mods 游戏映射没有对应的来源和账号配置。"));
        }
        Ok(())
    }

    fn game(mut self, id: &str) -> Sources {
        // 消耗被固定的清单快照，用零额外复制交出端点及该游戏的站点字段。
        let sites = self.games.remove(id).unwrap_or_default();
        let available = self.provides_endpoints();
        Sources {
            gamebanana: self.gamebanana.zip(sites.gamebanana),
            nexus: self.nexus.zip(sites.nexus),
            websites: sites.websites,
            available,
            nexus_account_url: self.nexus_account_url,
        }
    }
}

// HTTPS 入口只允许导航；不会把书签转成可携带密钥的 API 地址。
impl Sites {
    fn validate(&self) -> io::Result<()> {
        if self.gamebanana == Some(0) {
            return Err(invalid("GameBanana 游戏 ID 无效。"));
        }
        if self.nexus.as_deref().is_some_and(|id| !valid_domain(id)) {
            return Err(invalid("Nexus Mods 游戏域名无效。"));
        }
        for (name, url) in &self.websites {
            if name.trim().is_empty() {
                return Err(invalid("Mod 网站名称不能为空。"));
            }
            source_catalog::https(url)?;
        }
        Ok(())
    }
}

fn valid_domain(id: &str) -> bool {
    // 游戏域名作为路径段和 nxm 协议主机，不能携带分隔符或转义。
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

// 发布候选和活动文件使用同一校验，不能激活客户端无法解析的索引。
pub(crate) fn version(bytes: &[u8]) -> io::Result<ResourceVersion> {
    Catalog::load(bytes).map(|catalog| catalog.version)
}

pub(super) fn for_game(id: &str) -> io::Result<Sources> {
    if let Some(root) = crate::development_resources() {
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

#[cfg(test)]
mod tests {
    use super::*;

    // 保留旧书签，但不使用退役内嵌端点冒充新配置。
    #[test]
    fn old_active_manifest_can_upgrade_but_cannot_supply_endpoints() -> io::Result<()> {
        let old = br"version = 1
[games.test]
gamebanana = 42
websites.Site = 'https://example.org/'
";
        let sites = Catalog::load(old)?.game("test");
        assert!(!sites.available && sites.gamebanana.is_none());
        assert_eq!(sites.websites["Site"], "https://example.org/");
        for release in ["2", "\"1.0.0\""] {
            let text = format!("version={release}\n[games.test]\ngamebanana=42\n");
            assert!(version(text.as_bytes()).is_err());
        }
        Ok(())
    }
}
