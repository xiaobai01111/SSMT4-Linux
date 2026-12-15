//! 桌面读写当前游戏的原生配置，前缀管理以已保存的设置及安装登记为准。

mod arguments;
mod capture;
mod options;
mod prefix;
pub(super) mod profile;
pub(super) mod runtime;
pub use runtime::{runtime_query, runtime_worker};
pub(super) mod session;

use crate::server::{
    database,
    filesystem::{UserDirs, locations::storage_session},
    game_install::{guard, manifest},
    resource_updater::game,
};
use options::Options;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    path::Path,
    time::{Duration, Instant},
};

/// 编辑请求同时携带原始基线和规范化草稿。持久化仍使用单份配置限额。
pub const PROFILE_EDIT_LIMIT: usize = 20 * 1024 * 1024;

// 预先验证默认档案、表单协议和环境引用，不创建玩家档案。
pub(super) fn validate_runtime() -> io::Result<()> {
    options::template()?;
    runtime::validate_environment_resources()?;
    runtime::validate_log_resources()?;
    let form: Value = crate::distribution::runtime("gameRuntimeForm")?;
    if form["version"] != 1 || form["panels"].as_array().is_none_or(Vec::is_empty) {
        return Err(io::Error::other("运行表单 gameRuntimeForm 的协议或分组无效"));
    }
    Ok(())
}

fn registered(db: &Connection, id: &str) -> io::Result<()> {
    // 已登记的启动路径不需要重新解析工作树索引，导入的启动策略随绑定冻结。
    let installed = "SELECT EXISTS(SELECT 1 FROM game_installations WHERE game_id=?1
        UNION ALL SELECT 1 FROM game_directory_imports WHERE game_id=?1)";
    if db.query_row(installed, [id], crate::server::database::first_column).map_err(io::Error::other)? {
        return Ok(());
    }
    game::require_resource(db, id)
}

fn prefix_request((db, id): (&Connection, &str), action: &str, input: impl Read) -> io::Result<Value> {
    // 只有这三种动作可以进入前缀路径比较；其他配置操作不触发文件访问。
    if !matches!(action, "open-prefix" | "backup-prefix" | "rebuild-prefix") {
        return Err(io::Error::other("未知的游戏配置操作。"));
    }
    // 与运行或卸载争用同一游戏锁；打开文件管理器时只读取当前路径。
    let _lease = (action != "open-prefix").then(|| guard::game(id)).transpose()?;
    let options = Options::new(&profile::load(db, id)?.unwrap_or_else(|| serde_json::json!({})))?;
    // 路径参数只作比较。文件系统目标始终由当前配置和安装登记解析。
    let mut expected = String::new();
    input.take(16 * 1024).read_to_string(&mut expected)?;
    let path = prefix::operate((db, id), &options.launch, (action, Path::new(&expected)))?;
    Ok(json!({"path": path}))
}

// 草稿只用于只读查询；启动延迟读取保存的配置，先建立同会话采集上下文。
fn operate((db, id): (&Connection, &str), action: &str, input: impl Read) -> io::Result<Value> {
    match action {
        "runtime-tokens" => Ok(json!(runtime::argument_tokens()?)),
        "preview" | "paths" | "import-draft" => profile::query((db, id), action, input),
        "edit" => profile::edit(db, id, input),
        "save" | "patch" => {
            // 两种写入共用输入限额与基本格式校验，局部修改另行校验允许写入的字段。
            let payload = profile::input(input)?;
            let submit = if action == "patch" { profile::patch } else { profile::save };
            submit(db, id, payload)
        }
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

fn migoto_check(id: &str, input: impl Read) -> io::Result<Value> {
    let profile = profile::input(input)?;
    // 预检只查已初始化的活动库，不会迁移旧配置、创建库或写入任何游戏设置。
    let _storage = storage_session(false)?;
    let config = crate::server::filesystem::locations::read_config_root()?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "业务数据库缺失"))?;
    let database = database::Database::open_read_only_in(&config).map_err(io::Error::other)?;
    let db = database.read_connection().map_err(io::Error::other)?;
    registered(db, id)?;
    runtime::for_game(id, |_| runtime::mod_bridge::check((db, id), profile))
}

/// 查询与保存共用入口，前缀路径从 stdin 读取。
pub fn ui_game_profile(args: &[OsString], input: impl Read, out: impl Write) -> io::Result<()> {
    let (action, id, publisher_job) = arguments(args)?;
    match action {
        "loader-check" | "migoto-check" => serde_json::to_writer(out, &migoto_check(id, input)?).map_err(io::Error::from),
        "session" | "stop" => serde_json::to_writer(out, &session_request(action, id, input)?).map_err(io::Error::from),
        _ => registered_request((action, id, publisher_job), input, out),
    }
}

fn registered_request((action, id, publisher_job): (&str, &str, Option<&str>), input: impl Read, out: impl Write) -> io::Result<()> {
    // 启动与 Prefix 写操作持有布局租约，防止执行期间切换数据根。
    let (_layout, environment) = match action {
        "launch" | "launch-publisher" => {
            let (lease, environment) = launch_resources(id)?;
            (Some(lease), environment)
        }
        "backup-prefix" | "rebuild-prefix" => (Some(writable_layout()?.0), None),
        _ => (None, None),
    };
    // 登记检查和随后的配置读取使用同一活动数据库，不在命令执行中途重新解析数据根。
    let db = database::for_user()?;
    let conn = db.read_connection().map_err(io::Error::other)?;
    registered(conn, id)?;
    // 已保存档案按原值读取。首页读图可能独占资源根，但不影响这项配置查询。
    if action == "read" {
        return serde_json::to_writer(out, &profile::load(conn, id)?).map_err(io::Error::from);
    }
    if matches!(action, "launch" | "launch-publisher") {
        return runtime::operate((conn, id), (environment.as_deref(), publisher_job), out);
    }
    serde_json::to_writer(out, &runtime::for_game(id, |_| operate((conn, id), action, input))?)?;
    Ok(())
}

fn writable_layout() -> io::Result<(File, UserDirs)> {
    let lease = crate::server::filesystem::locations::writer_session()?;
    let dirs = UserDirs::current()?;
    dirs.open_data_dir()?;
    Ok((lease, dirs))
}

fn launch_resources(id: &str) -> io::Result<(File, Option<String>)> {
    let deadline = Instant::now() + Duration::from_millis(750);
    loop {
        let (layout, dirs) = writable_layout()?;
        let binding = game::runtime_environment(&dirs.data_dir(), id);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !binding.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock) {
            // 成功时把布局租约交给启动，其他错误或超时保留原始诊断。
            return binding.map(|environment| (layout, environment));
        }
        // 先释放布局，且尚未打开业务库、游戏和 Prefix 租约。下一次重新核验当前根。
        drop(layout);
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

// 检查平台字符串和游戏编号后才打开数据库，避免非法调用触发存储初始化。
fn arguments(args: &[OsString]) -> io::Result<(&str, &str, Option<&str>)> {
    let (action, game, publisher_job) = match args {
        [action, game] if action != "launch-publisher" => (action, game, None),
        [action, game, job] if action == "launch-publisher" => {
            (action, game, Some(job.to_str().filter(|job| publisher_generation(job)).ok_or_else(invalid_request)?))
        }
        _ => return Err(invalid_request()),
    };
    let id = game.to_str().filter(|id| manifest::valid_id(id)).ok_or_else(invalid_request)?;
    Ok((action.to_str().ok_or_else(invalid_request)?, id, publisher_job))
}

fn publisher_generation(job: &str) -> bool {
    // 代次按规范十进制解析；不接受符号、前导零或 SQLite 主键范围以外的输入。
    !job.starts_with('0') && job.bytes().all(|b| b.is_ascii_digit()) && job.parse::<i64>().is_ok()
}

fn invalid_request() -> io::Error {
    io::Error::other("无效的游戏配置请求。")
}
