//! 旧清单可用于版本比较和网页导航，但不含本版本要求的能力声明。

use super::{ResourceVersion, gamebanana, invalid, nexus};
use crate::server::source_catalog::https;
use serde::Deserialize;
use std::{collections::BTreeMap, io};

// 旧字段只参加兼容性解析和版本比较，不供新协议分派。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    pub version: ResourceVersion,
    games: BTreeMap<String, Sites>,
    gamebanana: Option<gamebanana::Config>,
    nexus: Option<nexus::Config>,
    nexus_account_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sites {
    gamebanana: Option<u64>,
    nexus: Option<String>,
    #[serde(default)]
    websites: BTreeMap<String, String>,
}

// 旧清单仅需保留公开书签。验证结束后立即释放旧版端点配置。
pub(super) struct Bookmarks {
    pub version: ResourceVersion,
    games: BTreeMap<String, BTreeMap<String, String>>,
}

impl Catalog {
    // 旧发布清单与原版共享端点校验，坏清单不能作为有效更新基线。
    pub(super) fn load(bytes: &[u8]) -> io::Result<Bookmarks> {
        let catalog: Self = toml::from_slice(bytes).map_err(io::Error::other)?;
        catalog.validate()?;
        let games = catalog.games.into_iter().map(|(id, sites)| (id, sites.websites)).collect();
        Ok(Bookmarks { version: catalog.version, games })
    }

    fn validate(&self) -> io::Result<()> {
        if self.version == ResourceVersion::Legacy(0) {
            return Err(invalid("Mod 来源清单版本无效。"));
        }
        self.gamebanana.as_ref().map(gamebanana::Config::validate).transpose()?;
        self.nexus.as_ref().map(nexus::Config::validate).transpose()?;
        self.nexus_account_url.as_deref().map(https).transpose()?;
        for sites in self.games.values() {
            self.validate_mapping(sites)?;
            super::registry::validate_websites(&sites.websites)?;
        }
        Ok(())
    }

    // 只有最早的整数版本允许单独声明站点映射和导航。
    fn validate_mapping(&self, sites: &Sites) -> io::Result<()> {
        let missing = self.version > ResourceVersion::Legacy(1) && sites.gamebanana.is_some() && self.gamebanana.is_none();
        if sites.gamebanana == Some(0) || missing {
            return Err(invalid("旧版 Mod 来源游戏编号或端点无效。"));
        }
        if let Some(domain) = &sites.nexus {
            // 旧字段使用可嵌入授权主机的规范域名，不接受额外字符。
            check_domain(domain)?;
            if self.nexus.is_none() || self.nexus_account_url.is_none() {
                return Err(invalid("旧版 Mod 来源游戏映射缺少端点或账号地址。"));
            }
        }
        Ok(())
    }
}

impl Bookmarks {
    // 纯导航数据仍能展示，因此不用向用户要求重新配置已有书签。
    pub(super) fn websites(mut self, id: &str) -> BTreeMap<String, String> {
        let sites = self.games.remove(id);
        sites.unwrap_or_default()
    }
}

// 此校验基于上一版清单格式，只决定能否保留已有书签。
fn check_domain(domain: &str) -> io::Result<()> {
    if domain.is_empty() || !domain.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err(invalid("旧版 Mod 来源的游戏域名无效。"));
    }
    Ok(())
}
