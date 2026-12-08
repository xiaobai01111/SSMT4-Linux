//! 启动器来自已校验的渠道配置；离线时只查同一代安装登记。
use super::{manifest::validate_path, registry::Installed};
use crate::server::resource_updater::game::InstallSource;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

// 这是传给界面和运行助手的投影，刻意不携带下载地址或安装器参数。
#[derive(Debug, PartialEq, Eq, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrefixLauncher {
    pub(crate) name: String,
    pub(crate) path: String,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl PrefixLauncher {
    /// 核验冻结计划和已登记记录时沿用来源配置的同一规则。
    pub(crate) fn validate(&self) -> io::Result<()> {
        Self::validate_fields(&self.name, &self.path)
    }

    pub(crate) fn validate_fields(name: &str, path: &str) -> io::Result<()> {
        // 展示名不得让错误消息被换行或终端控制字符截断。
        if name.trim().is_empty() || name.chars().any(char::is_control) {
            return Err(invalid("前缀启动器缺少有效名称"));
        }
        validate_exe(path)
    }

    // 把渠道和描述符一起保存；任务与计划摘要由登记行本身绑定。
    pub(super) fn serialize_for_channel(channel: &str, launcher: Option<&Self>) -> serde_json::Result<Option<String>> {
        launcher.map(|launcher| serde_json::to_string(&(channel, launcher))).transpose()
    }

    fn stored_for_channel(channel: &str, data: &str) -> io::Result<Option<Self>> {
        let (saved_channel, launcher): (String, Self) = serde_json::from_str(data)?;
        launcher.validate()?;
        // 即使安装登记的渠道被改写，也不能借用另一渠道的缓存。
        Ok((saved_channel == channel).then_some(launcher))
    }
}

// Windows 语义继续由发行清单校验器负责，不能用 Linux 路径规范化来代替。
pub(crate) fn validate_exe(path: &str) -> io::Result<()> {
    if !Path::new(path).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
        return Err(invalid("前缀启动器必须是 Wine C: 根下的相对 .exe 路径"));
    }
    validate_path(path)
}

pub(crate) fn select(db: &Connection, row: &Installed, source: Option<&InstallSource>) -> io::Result<Option<PrefixLauncher>> {
    select_for_launch((db, row), source, true)
}

pub(crate) fn select_for_launch(
    (db, row): (&Connection, &Installed),
    source: Option<&InstallSource>,
    persist: bool,
) -> io::Result<Option<PrefixLauncher>> {
    // 调用者已核验在线收据；在 SQLite 中再比对任务、游戏、计划和渠道。
    let identity = params![row.job_id, row.game_id, row.plan_sha256, row.channel];
    let stored: Option<String> = db
        .query_row(
            "SELECT prefix_launcher FROM game_installations WHERE job_id=?1 AND game_id=?2 AND plan_sha256=?3 AND channel=?4",
            identity,
            crate::server::database::first_column,
        )
        .map_err(io::Error::other)?;
    // 即使后来渠道改为外部前置，也不能覆盖本次向导已经验收的 C: 或 G: 入口。
    if row.prefix_entry().is_some() || stored.as_deref() == Some("null") {
        return Ok(None);
    }
    let offline = stored.as_deref().map(|data| PrefixLauncher::stored_for_channel(&row.channel, data)).transpose()?.flatten();
    // 来源不可核验或渠道已撤下时，不能取消同一安装已核验的必要启动器。
    let Some(current) = source.and_then(|source| source.prefix_launcher(&row.channel)) else {
        return Ok(offline);
    };
    // 状态可能频繁轮询；重复观察同一个值不应争用写事务。
    if current == offline.as_ref() {
        return Ok(offline);
    }
    // 预检仍可报告最新身份，但不在查询时更新离线缓存。
    if !persist {
        return Ok(current.cloned());
    }
    let value = PrefixLauncher::serialize_for_channel(&row.channel, current)?;
    // 展示缓存不能覆盖已经卸载或另行发布的安装。
    let sql = "UPDATE game_installations SET prefix_launcher=?1 WHERE job_id=?2 AND game_id=?3 AND plan_sha256=?4 AND channel=?5";
    let fields = params![value, row.job_id, row.game_id, row.plan_sha256, row.channel];
    let updated = db.execute(sql, fields).map_err(io::Error::other)?;
    if updated != 1 {
        return Err(invalid("前缀启动器所属的安装已变化"));
    }
    Ok(current.cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_prefix_launcher_is_a_named_windows_executable() -> io::Result<()> {
        let mut launcher = PrefixLauncher { name: "Example Launcher".into(), path: "Program Files/Example/Hub.EXE".into() };
        launcher.validate()?;
        // 保留宿主和 Windows 对相同字符串解释不一致的回归用例。
        for rejected in [
            "../hub.exe",
            "one/./hub.exe",
            "/hub.exe",
            "C:/hub.exe",
            "one\\hub.exe",
            "NUL.exe",
            "LPT²/hub.exe",
            "one/hub.exe ",
            "hub.sh",
            ".exe",
        ] {
            launcher.path = rejected.into();
            assert!(launcher.validate().is_err(), "{rejected}");
        }
        launcher.path = "Hub.exe".into();
        launcher.name = " \t".into();
        assert!(launcher.validate().is_err());
        Ok(())
    }
}
