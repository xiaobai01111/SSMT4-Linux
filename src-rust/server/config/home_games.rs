//! 首页按添加顺序保存稳定游戏 ID，资源改名、换图和数据目录迁移都不影响选择。

use super::{Config, Scope, Settings, invalid};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io,
};

const IDS: &str = "home_game_ids";
const SELECTED: &str = "home_game_selected";

const FIELDS: [&str; 2] = [IDS, SELECTED];

pub(in crate::server) fn is_field(key: &str) -> bool {
    FIELDS.contains(&key)
}

// 复用首页规则，排除无效 ID 和不属于列表的旧选中项。
pub(in crate::server) fn recovery_fields(fields: &Settings) -> Option<Settings> {
    let games = HomeGames::from_settings(fields);
    if games.ids.is_empty() {
        return None;
    }
    let mut projected = Settings::new();
    games.save(&mut projected);
    Some(projected)
}

pub(in crate::server) fn recovery_changed(before: Option<&Settings>, after: &Settings) -> bool {
    FIELDS.into_iter().any(|key| before.and_then(|fields| fields.get(key)) != after.get(key))
}

#[derive(Serialize)]
struct HomeGames {
    ids: Vec<String>,
    selected: Option<String>,
}

// ID 与游戏包协议一致，因而可用空格分隔，显示名和资源路径均不写入偏好。
fn valid_id(id: &str) -> bool {
    (1..=96).contains(&id.len()) && id.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
}

impl HomeGames {
    fn from_settings(fields: &Settings) -> Self {
        // 保留第一次出现的位置，兼容手工编辑后带有重复项或多余空格的配置。
        let stored_ids = fields.get(IDS);
        let mut seen = HashSet::new();
        let ids: Vec<_> = stored_ids
            .into_iter()
            .flat_map(|s| s.split_whitespace())
            .filter(|id| valid_id(id) && seen.insert(*id))
            .map(str::to_owned)
            .collect();
        // 旧安装允许两个字段都缺失；手动移除选中项时回退到首项。
        let preferred = fields.get(SELECTED);
        let selected = preferred.filter(|id| ids.contains(id)).or(ids.first()).cloned();
        Self { ids, selected }
    }

    // 只为成功提交的变更记录实际条目数。高频查询只返回快照。
    fn desktop(&self, action: Option<&str>) -> Value {
        let log = action.map(|action| json!(["INFO", format!("dock_{action}"), format!("Dock 配置已保存，现有 {} 项", self.ids.len())]));
        json!({"value":self,"log":log})
    }

    // 游戏库添加为幂等操作，不把正在使用的工作区切走。
    fn add(&mut self, id: &str) {
        if !self.ids.iter().any(|saved| saved == id) {
            self.ids.push(id.to_owned());
        }
    }

    fn select(&mut self, id: &str) {
        self.add(id);
        self.selected = Some(id.to_owned());
    }

    // 移除当前游戏后选择剩余的首项；没有其他游戏时恢复默认背景。
    fn unpin(&mut self, id: &str) {
        self.ids.retain(|saved| saved != id);
        if self.selected.as_deref() == Some(id) {
            self.selected = self.ids.first().cloned();
        }
    }

    fn save(self, fields: &mut Settings) {
        // 两个字段在同一配置锁内发布，退出或并发添加均不会留下半次选择。
        fields.insert(IDS.into(), self.ids.join(" "));
        fields.insert(SELECTED.into(), self.selected.unwrap_or_default());
    }
}

// 页面取得目录后资源可能已经撤销。仅移除旧入口和直接 CLI 操作允许使用未登记的标识。
fn verify_window_target(config: &Config, target: (&OsStr, &str), window: bool) -> io::Result<()> {
    let (action, id) = target;
    if !window || action == "remove" {
        return Ok(());
    }
    let db = crate::server::database::for_config(config)?;
    let connection = db.read_connection().map_err(io::Error::other)?;
    crate::server::resource_updater::game::require_resource(connection, id)
}

fn update(config: &Config, target: (&OsStr, &OsStr), window: bool) -> io::Result<Settings> {
    let (action, id) = target;
    let Some(id) = id.to_str().filter(|id| valid_id(id)) else {
        return Err(invalid("无效的首页游戏标识"));
    };
    let edit = match action.to_str() {
        Some("add") => HomeGames::add,
        Some("select") => HomeGames::select,
        Some("remove") => HomeGames::unpin,
        _ => return Err(invalid("未知的首页游戏操作")),
    };
    verify_window_target(config, (action, id), window)?;
    // 修改时重新读盘并合并其他窗口的操作，页面无需传回整份列表。
    config.save(Scope::Global, |fields| {
        let mut games = HomeGames::from_settings(fields);
        edit(&mut games, id);
        games.save(fields);
    })
}

/// 无参数的查询兼容还没有首页游戏的旧配置，写入失败时保留上一次选择。
pub(super) fn command(args: &[OsString], out: impl io::Write, window: bool) -> io::Result<()> {
    let config = Config::for_user()?;
    let fields = match args {
        [] => config.observe(Scope::Global)?,
        [action, id] => update(&config, (action, id), window)?,
        _ => return Err(invalid("首页游戏操作需要一个游戏标识")),
    };
    let snapshot = HomeGames::from_settings(&fields);
    if window {
        let action = args.first().and_then(|v| v.to_str());
        return Ok(serde_json::to_writer(out, &snapshot.desktop(action))?);
    }
    Ok(serde_json::to_writer(out, &snapshot)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_counts_saved_ids_only_after_mutations() {
        let mut games = HomeGames::from_settings(&Settings::new());
        assert!(games.desktop(None)["log"].is_null());
        // 重复选中为幂等操作，实际回执只计一次。
        games.add("demo");
        games.select("demo");
        let saved = games.desktop(Some("select"));
        assert_eq!(saved["value"], json!({"ids":["demo"],"selected":"demo"}));
        assert_eq!(saved["log"], json!(["INFO", "dock_select", "Dock 配置已保存，现有 1 项"]));
    }
}
