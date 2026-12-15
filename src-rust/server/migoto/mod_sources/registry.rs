//! 来源与游戏映射由清单登记，原生协议实现只解释已登记端点及其书面能力。

use super::{Provider, ResourceVersion, Sources, gamebanana, invalid, nexus, valid_id};
use crate::server::{config::remote_token, source_catalog::https};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

// 从数组保留声明顺序，首个与游戏匹配的来源作为目录默认项。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    pub version: ResourceVersion,
    providers: Vec<Definition>,
    games: BTreeMap<String, Sites>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    id: Provider,
    name: String,
    api: ApiConfig,
    account: Option<Account>,
    grant_scheme: Option<String>,
}

// 协议标签只分派既有网络实现，不能用来推导任务或账号的来源标识。
#[derive(Deserialize)]
#[serde(tag = "protocol", rename_all = "kebab-case")]
enum ApiConfig {
    GamebananaV11(gamebanana::Config),
    NexusV3(nexus::Config),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct Account {
    pub url: String,
    pub credential_key: remote_token::Key,
}

// 来源登记时用协议检查游戏键的类型，数字与字符串不会隐式转换。
#[derive(Deserialize)]
#[serde(untagged)]
enum GameKey {
    Number(u64),
    Domain(String),
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sites {
    #[serde(default)]
    providers: BTreeMap<Provider, GameKey>,
    #[serde(default)]
    websites: BTreeMap<String, String>,
}

// 每个来源携带该游戏的绑定，网络实现只能访问已经选定的端点。
pub(in crate::server::migoto) struct RemoteSource {
    definition: Definition,
    key: GameKey,
}

pub(in crate::server::migoto) enum Api<'a> {
    GameBanana(&'a gamebanana::Config, u64),
    Nexus(&'a nexus::Config, &'a str),
}

impl Catalog {
    pub(super) fn load(bytes: &[u8]) -> io::Result<Self> {
        let catalog: Self = toml::from_slice(bytes).map_err(io::Error::other)?;
        catalog.validate()?;
        Ok(catalog)
    }

    // 先核对来源本身，再核对所有游戏引用同一份来源表。
    fn validate(&self) -> io::Result<()> {
        let ids = sources_by_id(&self.providers)?;
        for (game, sites) in &self.games {
            sites.validate(game, &ids)?;
        }
        Ok(())
    }

    // 运行时只携带所选游戏实际可用的来源和导航。
    pub(super) fn game(mut self, id: &str) -> Sources {
        let mut sites = self.games.remove(id).unwrap_or_default();
        let providers = self.providers.into_iter().filter_map(|definition| {
            let key = sites.providers.remove(&definition.id)?;
            Some(RemoteSource { definition, key })
        });
        Sources { providers: providers.collect(), websites: sites.websites, available: true }
    }
}

// 标识重复会让不同配置争用同一队列或凭据。拒绝整个冲突的清单。
fn sources_by_id(providers: &[Definition]) -> io::Result<BTreeMap<&Provider, &ApiConfig>> {
    // 先检查每条定义的完整性，再检查争用同一持久身份的定义。
    for source in providers {
        source.validate()?;
    }
    let ids = providers.iter().map(|source| (&source.id, &source.api)).collect::<BTreeMap<_, _>>();
    if ids.len() != providers.len() {
        return Err(invalid("Mod 来源标识重复。"));
    }
    // 即使显示名称不同，账号也不能读写另一条声明的凭据文件。
    let credentials = providers.iter().filter_map(|source| source.account.as_ref().map(|account| &account.credential_key));
    if credentials.clone().collect::<BTreeSet<_>>().len() != credentials.count() {
        return Err(invalid("Mod 来源账号凭据标识重复。"));
    }
    Ok(ids)
}

impl Sites {
    // 未登记的来源或与协议不符的游戏映射，会在发布预检阶段失败。
    fn validate(&self, game: &str, ids: &BTreeMap<&Provider, &ApiConfig>) -> io::Result<()> {
        if !valid_id(game) {
            return Err(invalid("Mod 来源清单中的游戏标识无效。"));
        }
        validate_websites(&self.websites)?;
        for (id, key) in &self.providers {
            let api = ids.get(id).ok_or_else(|| invalid(format!("游戏 {game} 引用了未登记的 Mod 来源 {}。", id.id())))?;
            api.for_game(key)?;
        }
        Ok(())
    }
}

impl Definition {
    // 公开目录协议不能接收凭据。需要账号的协议必须明确声明导航与凭据键。
    fn validate(&self) -> io::Result<()> {
        if self.name.trim().is_empty() || self.name.len() > 128 || self.name.chars().any(char::is_control) {
            return Err(invalid("Mod 来源显示名称无效。"));
        }
        if self.grant_scheme.as_deref().is_some_and(|scheme| !valid_scheme(scheme)) {
            return Err(invalid("Mod 下载许可的协议标识无效。"));
        }
        // 账号只是能力声明。它不能改变协议支持的公开和私有请求类型。
        match (&self.api, &self.account, &self.grant_scheme) {
            (ApiConfig::GamebananaV11(config), None, None) => config.validate(),
            (ApiConfig::NexusV3(config), Some(account), _) => {
                https(&account.url)?;
                config.validate()
            }
            _ => Err(invalid("Mod 来源缺少协议所需的账号声明或声明了该协议不支持的能力。")),
        }
    }
}

impl ApiConfig {
    // 同时用于入口验证及分派。即使活动索引损坏也不猜测游戏键。
    fn for_game<'a>(&'a self, key: &'a GameKey) -> io::Result<Api<'a>> {
        match (self, key) {
            (Self::GamebananaV11(config), GameKey::Number(game)) if *game > 0 => Ok(Api::GameBanana(config, *game)),
            (Self::NexusV3(config), GameKey::Domain(domain)) => {
                nexus::validate_game(domain)?;
                Ok(Api::Nexus(config, domain))
            }
            _ => Err(invalid("Mod 来源游戏映射无效或与其协议不符。")),
        }
    }
}

impl RemoteSource {
    pub(in crate::server::migoto) fn id(&self) -> &Provider {
        &self.definition.id
    }

    pub(in crate::server::migoto) fn name(&self) -> &str {
        &self.definition.name
    }

    // 操作期间不重读 TOML，避免混用资源更新前后的能力和地址。
    pub(in crate::server::migoto) fn api(&self) -> io::Result<Api<'_>> {
        self.definition.api.for_game(&self.key)
    }

    pub(in crate::server::migoto) fn account(&self) -> Option<&Account> {
        self.definition.account.as_ref()
    }

    // 缺省表示该来源不启用授权链接；提供链接时应向调用方报告。
    pub(in crate::server::migoto) fn grant_scheme(&self) -> Option<&str> {
        self.definition.grant_scheme.as_deref()
    }
}

// 书签只可通过系统浏览器导航，不能让列表中的外链变成 API 端点。
pub(super) fn validate_websites(websites: &BTreeMap<String, String>) -> io::Result<()> {
    for (name, url) in websites {
        if name.trim().is_empty() {
            return Err(invalid("Mod 网站名称不能为空。"));
        }
        https(url)?;
    }
    Ok(())
}

// 签名链接的方案用于匹配授权正文，不作为网络请求地址。
fn valid_scheme(scheme: &str) -> bool {
    let bytes = scheme.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+.-".contains(b))
}
