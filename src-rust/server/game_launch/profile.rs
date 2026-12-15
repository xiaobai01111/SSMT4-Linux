//! 按稳定游戏 ID 保存配置，整份提交和局部修改共用迁移、恢复记录与部署清理。

mod edit;
mod editor;
mod patch;
pub(super) use edit::edit;
pub(super) use editor::query;
pub(super) use patch::patch;

use super::{options::Options, runtime};
use crate::server::{
    config::Config,
    metadata::personal::{self, RowChange},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value};
use std::io::{self, Read};

const LIMIT: usize = 8 * 1024 * 1024;

/// 与桌面运行器一致，只有缺省模式的旧记录能沿用运行模板的选择。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum RuntimeMode {
    Proton,
    Native,
    Invalid,
}

impl RuntimeMode {
    pub(in crate::server) fn from_profile(profile: &Value) -> Self {
        runtime::protocol(&profile["runtime"]).unwrap_or(Self::Invalid)
    }

    // 绑定借启动时同一个只读入口，不能在持有登记事务时迁移旧配置。
    pub(in crate::server) fn saved(db: &Connection, game: &str) -> io::Result<Self> {
        let profile = load_for_launch(db, game)?;
        Ok(Self::from_profile(profile.as_ref().unwrap_or(&Value::Null)))
    }
}

fn parse_record(bytes: &[u8]) -> io::Result<(Value, bool)> {
    let value: Map<String, Value> = serde_json::from_slice(bytes)
        .map_err(|error| io::Error::other(format!("游戏配置 JSON 无效（第 {} 行，第 {} 列）。", error.line(), error.column())))?;
    normalize_record(value)
}

// 外部配置和数据库记录共用同一组兼容规则，导入格式不影响存储格式。
fn normalize_record(mut value: Map<String, Value>) -> io::Result<(Value, bool)> {
    check_groups(&value)?;
    // 只有安装登记提供版本；兼容旧配置，不让手填值进入读取回执或新写入。
    let info = value.get_mut("info").and_then(Value::as_object_mut);
    let removed = info.and_then(|info| info.remove("version")).is_some();
    Ok((Value::Object(value), removed))
}

pub(in crate::server) fn recovery_parse(text: &str) -> io::Result<Value> {
    if text.len() > 10 * 1024 * 1024 {
        return Err(io::Error::other("游戏配置超过数据库格式上限。"));
    }
    let (profile, _) = parse_record(text.as_bytes())?;
    Options::new(&profile)?.launch.validate()?;
    Ok(profile)
}

fn check_groups(value: &Map<String, Value>) -> io::Result<()> {
    // 空文档等价于默认设置；至少含一个已知分组的旧文件可以缺省其他分组。
    let resolve = |name: &str| value.get(name);
    let mut groups = ["info", "launch", "runtime"].iter().filter_map(|name| resolve(name)).peekable();
    if !value.is_empty() && groups.peek().is_none() {
        return Err(io::Error::other("游戏配置缺少有效分组。"));
    }
    if groups.all(Value::is_object) { Ok(()) } else { Err(io::Error::other("游戏配置分组必须是对象。")) }
}

fn payload(source: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    // 正文只从标准输入接收，避免把脚本路径及环境变量放在进程参数或日志中。
    let mut bytes = Vec::new();
    source.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other(format!("游戏配置超过 {} MiB。", limit / 1024 / 1024)));
    }
    Ok(bytes)
}

pub(super) fn input(source: impl Read) -> io::Result<Value> {
    parse_record(&payload(source, LIMIT)?).map(|(profile, _)| profile)
}

fn stored(db: &Connection, id: &str) -> io::Result<Option<Value>> {
    // 游戏 ID 来自资源目录，与具体安装任务号无关；重新安装不会丢失个人设置。
    let mut select = db.prepare("SELECT profile FROM game_launch_profiles WHERE game_id=?1").map_err(io::Error::other)?;
    // 在 SQLite 的行借用结束前解析 JSON，不再复制整段内嵌图像。
    select
        .query_row([id], |r| Ok(parse_record(r.get_ref(0)?.as_bytes()?).map(|(profile, _)| profile)))
        .optional()
        .map_err(io::Error::other)?
        .transpose()
}

// 执行读取已保存的原值，不把迁移的准备或确认回执列入启动依赖。
pub(super) fn load_for_launch(db: &Connection, id: &str) -> io::Result<Option<Value>> {
    if let Some(current) = stored(db, id)? {
        return Ok(Some(current));
    }
    read_legacy(id)
}

fn read_legacy(id: &str) -> io::Result<Option<Value>> {
    Config::for_user()?.read_legacy_profile(id)?.map(|text| parse_record(text.as_bytes()).map(|(profile, _)| profile)).transpose()
}

pub(in crate::server) fn load(db: &Connection, id: &str) -> io::Result<Option<Value>> {
    if let Some(current) = stored(db, id)? {
        return Ok(Some(current));
    }
    if crate::server::metadata::initialized().is_err() {
        return read_legacy(id);
    }
    // 新安装不生成 .conf；首次读取旧配置时，不覆盖已经由另一窗口保存的新值。
    Config::for_user()?.migrate_profile(id, |old| {
        let Some(old) = old else { return Ok(false) };
        let (profile, removed) = parse_record(old.as_bytes())?;
        let tx = write_lock(db)?;
        if stored(&tx, id)?.is_some() {
            return Ok(true);
        }
        // 仅在丢弃旧字段时重新编码；迁移后仍需比较迁移前的文件值。
        let normalized = removed.then(|| serde_json::to_string(&profile)).transpose()?;
        let record = ProfileWrite { id, text: normalized.as_deref().unwrap_or(old), legacy_before: Some(old) };
        record.publish(tx, None)?;
        Ok(true)
    })?;
    stored(db, id)
}

// 只同步已有的自定义主程序。自动模式继续跟随登记，不为它写死外部盘路径。
// 调用方持有登记写事务，并将本行的脱敏前后值与登记放入同一组恢复凭据。
pub(in crate::server) fn sync_executable(db: &Connection, id: &str, path: &std::path::Path) -> io::Result<Option<Value>> {
    let path = path.to_str().ok_or_else(|| io::Error::other("游戏主程序路径无法用 UTF-8 表示"))?;
    let sql = "SELECT json_extract(profile,'$.launch.executable') FROM game_launch_profiles WHERE game_id=?1";
    let old: Option<String> = db.query_row(sql, [id], |row| row.get(0)).optional().map_err(io::Error::other)?.flatten();
    if old.is_none_or(|value| value.is_empty() || value == path) {
        return Ok(None);
    }
    let before = personal::profile_value(db, id)?.ok_or_else(|| io::Error::other("游戏配置已变化"))?;
    let update = "UPDATE game_launch_profiles SET profile=json_set(profile,'$.launch.executable',?2) WHERE game_id=?1";
    let changed = db.execute(update, params![id, path]).map_err(io::Error::other)?;
    if changed != 1 {
        return Err(io::Error::other("未能同步自定义主程序"));
    }
    Ok(Some(before))
}

fn write_lock(db: &Connection) -> io::Result<Transaction<'_>> {
    Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(io::Error::other)
}

struct ProfileWrite<'a> {
    id: &'a str,
    text: &'a str,
    legacy_before: Option<&'a str>,
}

impl ProfileWrite<'_> {
    fn publish(&self, tx: Transaction<'_>, cleanup: Option<crate::server::migoto::Cleanup>) -> io::Result<()> {
        // 旧值迁移先在同一写锁下确认无行，因此也能复用正常保存的写语句。
        let sql = "INSERT INTO game_launch_profiles(game_id,profile) VALUES(?1,?2)
                   ON CONFLICT(game_id) DO UPDATE SET profile=excluded.profile";
        let target = RowChange::Profile { id: self.id, legacy_before: self.legacy_before };
        let (_, receipt) = personal::change(&tx, target, || {
            let affected = tx.execute(sql, params![self.id, self.text]).map_err(io::Error::other)?;
            Ok(affected)
        })?;
        if let Some(cleanup) = &cleanup {
            cleanup.prune()?;
        }
        // 来源提交之后才确认恢复点；失败不能重新跑带部署副作用的保存。
        let committed = tx.commit().map_err(io::Error::other).and_then(|()| receipt.finish());
        crate::server::migoto::Cleanup::after_prune(cleanup.as_ref(), committed)
    }

    fn persist((tx, id): (Transaction<'_>, &str), profile: &Value, legacy_before: Option<&str>) -> io::Result<()> {
        validate_submission((&tx, id), profile)?;
        let text = serde_json::to_string(profile)?;
        // 两个各自未超限的提交合并后仍可能超限。在准备部署清理和恢复记录之前拒绝。
        if text.len() > LIMIT {
            return Err(io::Error::other("游戏配置超过 8 MiB。"));
        }
        // 原生模式不经 Bridge；切换模式或关闭开关都可能需要撤掉旧部署。
        let disable_bridge = profile["launch"]["migotoEnabled"] != true || RuntimeMode::from_profile(profile) == RuntimeMode::Native;
        // 在另一个窗口能写入新开关之前，锁住旧设置仍可启动 Mod 的游戏。
        let cleanup = (disable_bridge && had_migoto(&tx, id)?).then(|| crate::server::migoto::Cleanup::plan(&tx, Some(id))).transpose()?;
        ProfileWrite { id, text: &text, legacy_before }.publish(tx, cleanup)
    }
}

// 允许先部署再打开游戏开关；保存仍关闭的配置不能撤销这次部署。
fn had_migoto(db: &Connection, id: &str) -> io::Result<bool> {
    let before = stored(db, id)?;
    Ok(before
        .is_some_and(|profile| profile["launch"]["migotoEnabled"] == true && RuntimeMode::from_profile(&profile) == RuntimeMode::Proton))
}

fn validate_submission(game: (&Connection, &str), profile: &Value) -> io::Result<()> {
    // 只检查语法，离线保存不要求已安装游戏或存在可用的工作进程。
    runtime::checked_runtime(profile)?;
    let launch = Options::new(profile)?.launch;
    launch.validate()?;
    if launch.relative_executable().is_some() {
        runtime::require_direct_game(game)?;
    }
    super::arguments::Arguments::tokenize(&launch.args)?;
    Ok(())
}

// 此处的行存在性只决定是否需要旧配置锁，局部修改仍须在 SQLite 写事务内重新取值。
fn with_legacy(db: &Connection, id: &str, apply: impl FnOnce(Option<&str>) -> io::Result<bool>) -> io::Result<()> {
    let sql = "SELECT EXISTS(SELECT 1 FROM game_launch_profiles WHERE game_id=?1)";
    let exists: bool = db.query_row(sql, [id], |row| row.get(0)).map_err(io::Error::other)?;
    if exists {
        apply(None).map(drop)
    } else {
        // 首次保存按旧配置锁 → SQLite 的顺序写入；正常保存不打开旧文件。
        Config::for_user()?.migrate_profile(id, apply)
    }
}

pub(super) fn save(db: &Connection, id: &str, profile: Value) -> io::Result<Value> {
    with_legacy(db, id, |legacy| {
        ProfileWrite::persist((write_lock(db)?, id), &profile, legacy)?;
        Ok(true)
    })?;
    Ok(profile)
}

// 多个窗口首次保存时，排队期间新提交的行优先于旧配置或默认值。
fn current(tx: &Connection, id: &str, legacy: Option<&str>) -> io::Result<Option<Value>> {
    match (stored(tx, id)?, legacy) {
        (None, Some(old)) => parse_record(old.as_bytes()).map(|(profile, _)| Some(profile)),
        (profile, _) => Ok(profile),
    }
}

#[cfg(test)]
mod tests {
    use super::{input, load, save};
    use crate::server::database::Database;
    use serde_json::{Value, json};

    #[test]
    fn manual_version_is_ignored_when_loading_and_saving() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let db = Database::open_at(&root.path().join("test.sqlite3"))?;
        let db = db.read_connection()?;
        let old = r#"{"info":{"displayName":"demo","version":"manual"},"runtime":{"proton":{"version":"custom"}}}"#;
        // 直接模拟旧版数据库中的原文，避免先走新版保存入口把旧字段过滤掉。
        let inserted = db.execute("INSERT INTO game_launch_profiles VALUES('demo',?1)", [old])?;
        assert_eq!(inserted, 1);
        let expected = json!({"info": {"displayName": "demo"}, "runtime": {"proton": {"version": "custom"}}});
        assert_eq!(load(db, "demo")?.as_ref(), Some(&expected));
        assert_eq!(save(db, "demo", input(old.as_bytes())?)?, expected);
        // 读取回执也会过滤，只有检查存储原文才能辨别保存时是否移除了版本。
        let sql = "SELECT profile FROM game_launch_profiles";
        let committed: String = db.query_row(sql, [], |row| row.get(0))?;
        assert_eq!(serde_json::from_str::<Value>(&committed)?, expected);
        Ok(())
    }
}
