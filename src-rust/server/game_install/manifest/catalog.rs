//! 发布索引只授权目标引用；所选目标才提供正文和安装动作。

use super::{
    Asset, Choice, Install, invalid,
    validate::{hex, valid_choice},
};
use serde::Deserialize;
use std::{collections::HashSet, io};

// 只收紧发布协议，冻结日志和 IPC 仍沿用 Choice 原有的表示。
// 这三个字段共同绑定发布身份，展示名称不参与匹配。
#[derive(Deserialize)]
#[serde(remote = "Choice", deny_unknown_fields)]
struct Selection {
    channel: String,
    quality: String,
    version: String,
}

// 目录只保存引用，列出发布项时无须读入全部游戏正文列表。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Index {
    schema: u32,
    #[serde(rename = "type")]
    kind: String,
    game_id: String,
    releases: Vec<Reference>,
}

// 包根相对路径和摘要同时匹配交付单才会授权读取目标。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reference {
    #[serde(with = "Selection")]
    pub(super) selection: Choice,
    pub(super) path: String,
    pub(super) sha256: String,
}

// 目标独立带协议版本，可在不改变列表字段的前提下升级安装动作。
// 重复声明选项是为了阻止同一交付单中的跨渠道、跨画质替换。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Target {
    schema: u32,
    #[serde(rename = "type")]
    kind: String,
    game_id: String,
    #[serde(with = "Selection")]
    pub(super) selection: Choice,
    pub(super) entry: String,
    pub(super) assets: Vec<Asset>,
    pub(super) install: Install,
}

// 空键表示不区分渠道或画质，其余键不承载本地化名称。
fn valid_key(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let mut bytes = s.bytes();
    s.len() <= 96
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

fn read_index(bytes: &[u8], game_id: &str) -> io::Result<Index> {
    let index: Index = serde_json::from_slice(bytes)
        .map_err(|e| invalid(format!("无法读取 schema:2 game-install 安装索引，请更新或修复游戏资源来源：{e}")))?;
    if index.schema != 2 || index.kind != "game-install" || index.game_id != game_id {
        return Err(invalid("不是本游戏的 schema:2 game-install 安装索引，请更新或修复游戏资源来源"));
    }
    Ok(index)
}

fn check_selection(choice: &Choice) -> io::Result<()> {
    let version = &choice.version;
    // 版本是发行者的非空标签，不强制使用数字或 SemVer。
    let version_ok = !version.is_empty() && version.trim() == version && valid_choice(version);
    if valid_key(&choice.channel) && valid_key(&choice.quality) && version_ok {
        return Ok(());
    }
    Err(invalid("发布项的渠道、画质或版本无效"))
}

pub(super) fn index(bytes: &[u8], game_id: &str, mut verify_ref: impl FnMut(&str, &str) -> io::Result<()>) -> io::Result<Vec<Reference>> {
    let index = read_index(bytes, game_id)?;
    // 仅保留借用的查重键，不复制目录中的字符串。
    let mut keys = HashSet::with_capacity(index.releases.len());
    let mut paths = HashSet::with_capacity(index.releases.len());
    for item in &index.releases {
        check_selection(&item.selection)?;
        if !keys.insert(item.selection.key()) {
            return Err(invalid("安装索引包含重复的渠道与画质"));
        }
        if !paths.insert(item.path.as_str()) {
            return Err(invalid("安装索引包含重复的目标路径"));
        }
        if !hex(&item.sha256, 64) {
            return Err(invalid("安装索引的目标 SHA-256 无效"));
        }
        // 交付单检查复用来源租约，不提前读取或预取目标 JSON。
        verify_ref(&item.path, &item.sha256)?;
    }
    Ok(index.releases)
}

// 具体下载与解包约束由冻结计划统一校验，不在目录解析中推导。
pub(super) fn target(bytes: &[u8], game_id: &str, selection: &Choice) -> io::Result<Target> {
    let target: Target = serde_json::from_slice(bytes)
        .map_err(|e| invalid(format!("无法读取 schema:1 game-install-target 安装目标，请修复游戏资源来源：{e}")))?;
    if target.schema != 1 || target.kind != "game-install-target" || target.game_id != game_id {
        return Err(invalid("不是本游戏的 schema:1 game-install-target 安装目标，请修复游戏资源来源"));
    }
    if target.selection != *selection {
        return Err(invalid("安装目标的选择与索引不一致"));
    }
    Ok(target)
}
