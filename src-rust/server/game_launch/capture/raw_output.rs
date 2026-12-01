//! 只有已保存的开关或启动器环境中的显式请求才保存原始输出。

use crate::server::{filesystem::open_fixed_logs, logging::storage_policy::StoragePolicy, task_cache};
use serde_json::{Value, json};
use std::{env, ffi::OsStr, io, os::unix::fs::MetadataExt};

const GROUP: &str = "game-raw";

pub(super) fn settings(app: &str, token: &str) -> io::Result<Option<Value>> {
    let forced = env::var_os("SSMT4_RAW_GAME_LOG").as_deref() == Some(OsStr::new("1"));
    // 每次启动读取已保存的值；读不到授权时关闭，不沿用上次的开关。
    if !forced && !StoragePolicy::load().is_ok_and(|policy| policy.raw_game_capture) {
        return Ok(None);
    }
    let (path, _, logs) = open_fixed_logs(true)?;
    let dir = task_cache::child(&logs, OsStr::new(GROUP))?;
    let info = dir.metadata()?;
    if info.mode() & 0o077 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "原始游戏日志目录不私密"));
    }
    let path = path.join(GROUP);
    let directory = path.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "原始游戏日志路径无法交给执行器"))?;
    // 目录描述符不进入游戏隔离组；执行器按身份重新打开。文件名只用登记编号和会话代号。
    Ok(Some(json!({"directory": directory, "device": info.dev().to_string(), "inode": info.ino().to_string(),
        "stem": format!("{app}-{token}")})))
}
