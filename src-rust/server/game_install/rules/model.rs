//! 规则只描述托管游戏内的文件和固定的启动设置；
//! 资源不能提交宿主路径或 shell 命令。

use super::invalid;
use crate::server::game_install::{manifest, manifest::Choice};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::io;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Rules {
    rules: Vec<toml::Table>,
}

// 单独取出三个筛选列表，剩余字段再按具体动作严格解析。
fn selected(table: &mut toml::Table, key: &str, actual: &str) -> io::Result<bool> {
    // 缺省列表匹配全部安装，显式空列表则匹配不到任何安装。
    let Some(values) = table.remove(key) else {
        return Ok(true);
    };
    let values: Vec<String> = values.try_into().map_err(invalid)?;
    Ok(values.iter().any(|s| s == actual))
}

impl Rules {
    // 首装只冻结前置要求，文件操作始终等用户手动接受。
    pub(crate) fn required_launcher(self, choice: &Choice) -> io::Result<Option<String>> {
        let rules = self.select(choice)?;
        let mut launchers = rules.iter().filter_map(Action::launcher);
        let first = launchers.next().map(str::to_owned);
        // 多条前置命中时无法唯一确定启动程序，应让作者修正规则。
        if launchers.next().is_some() {
            return Err(invalid("启动前置重复"));
        }
        Ok(first)
    }

    pub(super) fn select(self, row: &Choice) -> io::Result<Vec<Action>> {
        let mut rules = Vec::new();
        for mut table in self.rules {
            // 三类筛选都要解析，前一项不匹配也要报告后续错误。
            let matches = selected(&mut table, "channels", &row.channel)?
                & selected(&mut table, "qualities", &row.quality)?
                & selected(&mut table, "versions", &row.version)?;
            let mut action: Action = toml::Value::Table(table).try_into().map_err(invalid)?;
            action.validate()?;
            if matches {
                rules.push(action);
            }
        }
        Ok(rules)
    }
}

// 可选中间层只作提示；
// 必需中间层会在任何下载或写入之前阻止应用。
// 未写 required 的待实现动作按必需处理，
// 避免遗漏作者的前置要求。
fn required() -> bool {
    true
}
fn one() -> usize {
    1
}

// 缺省和显式 JSON null 是两种不同的原值声明。
fn present_json<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Format {
    Json,
    Toml,
}
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Match {
    #[default]
    WholeLine,
    Literal,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Disable {
        path: String,
    },
    Install {
        path: String,
        url: String,
        size: u64,
        sha256: String,
    },
    Launcher {
        path: String,
    },
    SteamDeck {},
    Middleware {
        #[serde(default = "required")]
        required: bool,
    },
    SetField {
        path: String,
        format: Format,
        key_path: Vec<Value>,
        #[serde(default, deserialize_with = "present_json", skip_serializing_if = "Option::is_none")]
        from: Option<Value>,
        to: Value,
    },
    ReplaceText {
        path: String,
        #[serde(default, rename = "match")]
        mode: Match,
        #[serde(default = "one")]
        expected_matches: usize,
        from: String,
        to: String,
    },
}

// 回执只保留用于展示的动作与路径，不保存下载地址或配置内容。
#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum FileAction {
    Disable { path: String },
    Install { path: String },
    SetField { path: String },
    ReplaceText { path: String },
}

impl Action {
    pub(super) fn into_file_action(self) -> Option<FileAction> {
        Some(match self {
            Self::Disable { path } => FileAction::Disable { path },
            Self::Install { path, .. } => FileAction::Install { path },
            Self::SetField { path, .. } => FileAction::SetField { path },
            Self::ReplaceText { path, .. } => FileAction::ReplaceText { path },
            _ => return None,
        })
    }

    // 对被其他渠道筛掉的规则也检查路径和下载凭据。
    fn validate(&mut self) -> io::Result<()> {
        let path = match self {
            Self::Middleware { .. } | Self::SteamDeck {} => return Ok(()),
            Self::Disable { path } if path.to_ascii_lowercase().ends_with(".disable") => {
                return Err(invalid("已含 .disable 后缀"));
            }
            Self::Install { url, size, sha256, path } => {
                manifest::source_url(url)?;
                if !manifest::hex(sha256, 64) || *size > i64::MAX as u64 {
                    return Err(invalid("附加文件大小或摘要无效"));
                }
                path
            }
            Self::Disable { path } | Self::Launcher { path } | Self::SetField { path, .. } | Self::ReplaceText { path, .. } => path,
        };
        // 只允许显式省略根的 ./ 前缀；
        // 其余分量原样交给安装清单的路径校验。
        if let Some(relative) = path.strip_prefix("./") {
            *path = relative.to_owned();
        }
        manifest::validate_path(path)
    }

    // 错误消息只回显相对路径，不带远程 URL 上的临时查询参数。
    pub(super) fn path(&self) -> &str {
        match self {
            Self::Middleware { .. } => "Mod",
            Self::SteamDeck {} => "Steam Deck",
            Self::Disable { path }
            | Self::Launcher { path }
            | Self::SetField { path, .. }
            | Self::Install { path, .. }
            | Self::ReplaceText { path, .. } => path,
        }
    }

    pub(super) fn launcher(&self) -> Option<&str> {
        if let Self::Launcher { path } = self { Some(path) } else { None }
    }
}
