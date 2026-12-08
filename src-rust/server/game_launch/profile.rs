//! 整份配置按稳定游戏 ID 保存，只有启动相关字段会被宿主解释。

use super::{options::Options, runtime};
use crate::server::{
    config::Config,
    metadata::personal::{self, RowChange},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value};
use std::io::{self, Read};

const LIMIT: usize = 8 * 1024 * 1024;

fn parse_record(bytes: &[u8]) -> io::Result<(Value, bool)> {
    let mut value: Map<String, Value> = serde_json::from_slice(bytes)
        .map_err(|error| io::Error::other(format!("游戏配置 JSON 无效（第 {} 行，第 {} 列）。", error.line(), error.column())))?;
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

pub(super) fn input(source: impl Read) -> io::Result<Value> {
    // JSON 只从标准输入接收，避免把脚本路径及环境变量放在进程参数或日志中。
    let mut bytes = Vec::new();
    source.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::other("游戏配置超过 8 MiB。"));
    }
    parse_record(&bytes).map(|(profile, _)| profile)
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

pub(super) fn load(db: &Connection, id: &str) -> io::Result<Option<Value>> {
    if let Some(current) = stored(db, id)? {
        return Ok(Some(current));
    }
    if crate::server::metadata::initialized().is_err() {
        return read_legacy(id);
    }
    // 新安装不生成 .conf；首次读取旧配置时，不覆盖已经由另一窗口保存的新值。
    Config::for_user()?.migrate_profile(id, |old| {
        let Some(old) = old else { return Ok(()) };
        let (profile, removed) = parse_record(old.as_bytes())?;
        let tx = write_lock(db)?;
        if stored(&tx, id)?.is_some() {
            return Ok(());
        }
        // 仅在丢弃旧字段时重新编码；迁移后仍需比较迁移前的文件值。
        let normalized = removed.then(|| serde_json::to_string(&profile)).transpose()?;
        let record = ProfileWrite { id, text: normalized.as_deref().unwrap_or(old), legacy_before: Some(old) };
        record.publish(tx, None)
    })?;
    stored(db, id)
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

    fn persist(&self, db: &Connection, disable_bridge: bool) -> io::Result<()> {
        let tx = write_lock(db)?;
        // 在另一个窗口能写入新开关之前，锁住旧设置仍可启动 Mod 的游戏。
        let cleanup =
            (disable_bridge && had_migoto(&tx, self.id)?).then(|| crate::server::migoto::Cleanup::plan(&tx, Some(self.id))).transpose()?;
        self.publish(tx, cleanup)
    }
}

// 允许先部署再打开游戏开关；保存仍关闭的配置不能撤销这次部署。
fn had_migoto(db: &Connection, id: &str) -> io::Result<bool> {
    let sql = "SELECT EXISTS(SELECT 1 FROM game_launch_profiles WHERE game_id=?1 AND
        CASE WHEN json_valid(profile) THEN json_extract(profile,'$.launch.migotoEnabled')=1
        AND coalesce(json_extract(profile,'$.runtime.mode'),'proton')<>'native' ELSE 0 END)";
    db.query_row(sql, [id], crate::server::database::first_column).map_err(io::Error::other)
}

fn validate_submission(profile: &Value) -> io::Result<()> {
    // 正常提交还要用宿主 worker 校验；还原读取只能运行无副作用解析。
    let launch = Options::new(profile)?.launch;
    launch.validate()?;
    if launch.needs_worker_validation() {
        return runtime::validate_launch(&profile["launch"]);
    }
    Ok(())
}

pub(super) fn save(db: &Connection, id: &str, profile: Value) -> io::Result<Value> {
    validate_submission(&profile)?;
    let sql = "SELECT EXISTS(SELECT 1 FROM game_launch_profiles WHERE game_id=?1)";
    let exists: bool = db.query_row(sql, [id], |row| row.get(0)).map_err(io::Error::other)?;
    let text = serde_json::to_string(&profile)?;
    // 原生模式不经 Bridge；切换模式或关闭开关都可能需要撤掉旧部署。
    let disable_bridge = profile["launch"]["migotoEnabled"] != true || profile["runtime"]["mode"] == "native";
    let apply = |legacy_before: Option<&str>| ProfileWrite { id, text: &text, legacy_before }.persist(db, disable_bridge);
    if exists {
        apply(None)?;
    } else {
        // 首次保存按旧配置锁 → SQLite 的顺序写入；正常保存不打开旧文件。
        let config = Config::for_user()?;
        config.migrate_profile(id, apply)?;
    }
    Ok(profile)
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
