//! 桌面读写当前游戏的原生配置，前缀管理以已保存的设置及安装登记为准。

mod capture;
mod options;
mod prefix;
pub(super) mod profile;
pub(super) mod runtime;
pub(super) mod session;

use crate::server::{
    database,
    game_install::{guard, manifest},
    resource_updater::game,
};
use options::Options;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::Path,
};

fn registered(db: &Connection, id: &str) -> io::Result<()> {
    // 已登记的启动路径不需要重新解析工作树索引，导入的启动策略随绑定冻结。
    let installed = "SELECT EXISTS(SELECT 1 FROM game_installations WHERE game_id=?1
        UNION ALL SELECT 1 FROM game_directory_imports WHERE game_id=?1)";
    if db.query_row(installed, [id], crate::server::database::first_column).map_err(io::Error::other)? {
        return Ok(());
    }
    let present = match game::worktree_names()? {
        Some(names) => names.contains_key(id),
        None => {
            let sql = "SELECT EXISTS(SELECT 1 FROM game_resources WHERE id=?1)";
            db.query_row(sql, [id], crate::server::database::first_column).map_err(io::Error::other)?
        }
    };
    if !present {
        return Err(io::Error::other("找不到此游戏的登记。"));
    }
    Ok(())
}

fn prefix_request((db, id): (&Connection, &str), action: &str, input: impl Read) -> io::Result<Value> {
    // 只有这三种动作可以进入前缀路径比较；其他配置操作不触发文件访问。
    if !matches!(action, "open-prefix" | "backup-prefix" | "rebuild-prefix") {
        return Err(io::Error::other("未知的游戏配置操作。"));
    }
    // 与运行或卸载争用同一游戏锁；打开文件管理器时只读取当前路径。
    let _lease = (action != "open-prefix").then(|| guard::game(id)).transpose()?;
    let options = profile::load(db, id)?.as_ref().map(Options::new).transpose()?.unwrap_or_default();
    // 路径参数只作比较。文件系统目标始终由当前配置和安装登记解析。
    let mut expected = String::new();
    input.take(16 * 1024).read_to_string(&mut expected)?;
    let path = prefix::operate((db, id), &options.launch, (action, Path::new(&expected)))?;
    Ok(json!({"path": path}))
}

// 草稿只用于只读查询；启动延迟读取保存的配置，先建立同会话采集上下文。
fn operate((db, id): (&Connection, &str), action: &str, input: impl Read) -> io::Result<Value> {
    match action {
        "preview" | "paths" => runtime::inspect((db, id), profile::input(input)?, action),
        "session" | "stop" => session_request(action, id, input),
        _ => saved_configuration((db, id), action, input),
    }
}

// 配置和 Prefix 管理只读取已保存的资料，不参与会话调度。
fn saved_configuration((db, id): (&Connection, &str), action: &str, input: impl Read) -> io::Result<Value> {
    match action {
        "read" => Ok(profile::load(db, id)?.unwrap_or(Value::Null)),
        "save" => profile::save(db, id, profile::input(input)?),
        _ => prefix_request((db, id), action, input),
    }
}

// 状态只读取登记；终止请求不接收配置、PID 或超过一个代号的输入。
fn session_request(action: &str, id: &str, input: impl Read) -> io::Result<Value> {
    let lease = guard::lookup(id)?;
    if action == "session" {
        return session::status(lease);
    }
    let mut token = String::new();
    input.take(33).read_to_string(&mut token)?;
    session::stop(lease, &token)
}

/// 查询与保存共用入口，前缀路径从 stdin 读取。
pub fn ui_game_profile(args: &[OsString], input: impl Read, out: impl Write) -> io::Result<()> {
    let (action, id) = arguments(args)?;
    // 登记检查和随后的配置读取使用同一活动数据库，不在命令执行中途重新解析数据根。
    let db = database::for_user()?;
    let conn = db.read_connection().map_err(io::Error::other)?;
    registered(conn, id)?;
    if action == "launch" {
        return runtime::operate((conn, id), || profile::load(conn, id), out);
    }
    serde_json::to_writer(out, &operate((conn, id), action, input)?)?;
    Ok(())
}

// 检查平台字符串和游戏编号后才打开数据库，避免非法调用触发存储初始化。
fn arguments(args: &[OsString]) -> io::Result<(&str, &str)> {
    let [action, game] = args else {
        return Err(invalid_request());
    };
    let id = game.to_str().filter(|id| manifest::valid_id(id)).ok_or_else(invalid_request)?;
    let action = action.to_str().ok_or_else(invalid_request)?;
    Ok((action, id))
}

fn invalid_request() -> io::Error {
    io::Error::other("无效的游戏配置请求。")
}
