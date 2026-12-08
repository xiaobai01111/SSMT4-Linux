//! 用真实提交、回滚日志的读锁和独立助手进程区分「本次已提交」与「另一个写者写出了相同值」。
#[path = "profile_history.rs"]
mod profile_history;
use super::{Home, Result, close_fixture, db, initialized};
use crate::personal::register_game;
use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

// 同时登记未选游戏，避免把整库替换误判为只恢复单项。
const KIND: &str = "game_launch_profiles";
const KEY: &str = "selected";
const OTHER: &str = "unselected";
// 私有字段只来自活动业务库，不应出现在报告或受保护投影中。
const SECRET: &str = "private-merge-fixture";
const APPLY: &[&str] = &["ui-metadata", "apply"];
const STATUS: &[&str] = &["ui-metadata", "status"];

fn profile(name: &str, secret: &str) -> Value {
    json!({"info":{"name":name},"launch":{"migotoEnabled":false,"env":[{"key":"NEXUS_TOKEN","value":secret}]}})
}

fn read_profile(path: &Path, key: &str) -> Result<Value> {
    // 断言连接只读，避免丢失库时被夹具悄悄创建为空库。
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let raw = profile_bytes(&conn, key)?;
    Ok(serde_json::from_str(&raw)?)
}

fn profile_bytes(conn: &Connection, key: &str) -> Result<String> {
    let raw = conn.query_row("SELECT profile FROM game_launch_profiles WHERE game_id=?", [key], |r| r.get(0));
    Ok(raw.with_context(|| format!("读取游戏 {key} 的实际配置行"))?)
}

fn external(path: &Path, key: &str, value: &Value) -> Result {
    // 用独立连接模拟助手之外的写者，提交后不保留写事务。
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let updated = conn
        .execute("UPDATE game_launch_profiles SET profile=? WHERE game_id=?", (value.to_string(), key))
        .with_context(|| format!("写入游戏 {key} 的外部配置夹具"))?;
    assert_eq!(updated, 1);
    close_fixture(conn)
}

// 将可信来源和历史来源分开；一个来源可用不授权另一个来源。
fn item<'a>(r: &'a Value, source: &str) -> Option<&'a Value> {
    r["items"].as_array()?.iter().find(|i| i["kind"] == KIND && i["key"] == KEY && i["source"] == source)
}

struct Fixture {
    home: Home,
    path: PathBuf,
    old: String,
    latest: String,
}

impl Fixture {
    fn new() -> Result<Self> {
        let home = initialized()?;
        let path = db(&home);
        let conn = Connection::open(&path)?;
        register_game(&conn, KEY)?;
        register_game(&conn, OTHER)?;
        // 回滚日志模式下，后续才可用共享读锁确定地阻止独占提交。
        conn.pragma_update(None, "journal_mode", "DELETE")?;
        close_fixture(conn)?;
        // 两代可信状态由真实写者创建；不以 SQL 伪造代次或可信投影。
        let save = |key: &str, name: &str| {
            home.ok(&["ui-game-profile", "save", key], Some(&json!({"info":{"name":name},"launch":{"migotoEnabled":false}})))
        };
        save(OTHER, "another game")?;
        save(KEY, "earlier")?;
        let old = home.current_digest(KIND, KEY)?.context("缺少上一代")?;
        save(KEY, "latest")?;
        let latest = home.current_digest(KIND, KEY)?.context("缺少最新代")?;
        // 公共字段制造可报告的差异，私有字段留作合并后回读的证据。
        external(&path, KEY, &profile("outside", SECRET))?;
        assert_ne!(old, latest);
        Ok(Self { home, path, old, latest })
    }

    fn object(&self, digest: &str) -> PathBuf {
        self.home.metadata().join("objects").join(digest)
    }

    fn damage(&self) -> Result {
        crate::write_fixture(self.object(&self.latest), b"damaged current fixture")
    }

    fn with_damaged_current() -> Result<Self> {
        let f = Self::new()?;
        f.damage()?;
        Ok(f)
    }

    fn queue(&self, source: &str) -> Result {
        let r = self.home.check()?;
        let i = item(&r, source).context("缺少指定来源的启动配置")?;
        assert!(i["actions"].as_array().context("缺少恢复方向")?.contains(&json!("restore")), "{i}");
        // 计划只传报告返回的选择，不携带活动库中的凭据。
        assert!(!r.to_string().contains(SECRET));
        self.home.choose_item(&r, i, "restore")
    }

    fn saved_head(&self) -> Result<String> {
        Ok(self.home.current_digest(KIND, KEY)?.context("丢失可信头")?)
    }

    // 只打断索引结算窗口，以保留正常业务事务的真实提交结果。
    fn interrupt(&self, enabled: bool) -> Result {
        let conn = Connection::open_with_flags(self.home.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let ddl = if enabled {
            "CREATE TRIGGER stop_finish BEFORE DELETE ON steps BEGIN SELECT RAISE(ABORT,'fixture'); END"
        } else {
            "DROP TRIGGER stop_finish"
        };
        conn.execute_batch(ddl)?;
        close_fixture(conn)
    }

    fn pause_after_business_publish(&self) -> Result {
        self.interrupt(true)?;
        self.home.reject(APPLY)
    }

    fn swap_closed(&self) -> Result<PathBuf> {
        // 没有活动连接和随附事务文件，仅替换这个临时库。保留移开的原 inode 作独立断言。
        for suffix in ["sqlite3-wal", "sqlite3-shm", "sqlite3-journal"] {
            assert!(!self.path.with_extension(suffix).try_exists()?);
        }
        let original = self.home.0.path().join("detached.sqlite3");
        crate::move_fixture(&self.path, &original)?;
        // 逐字节复制后只改变文件身份，不靠配置值不同触发拒绝。
        fs::copy(&original, &self.path)?;
        assert_ne!(fs::metadata(&original)?.ino(), fs::metadata(&self.path)?.ino());
        Ok(original)
    }
}

#[test]
fn identical_replacement_invalidates_the_report_queued_plan_and_unsettled_commit() -> Result {
    for when in ["before-consent", "queued", "after-commit"] {
        let f = Fixture::new()?;
        // 分别保留未确认报告、待办、已发布待办，验证每段都绑定原库。
        let report = f.home.check()?;
        let id = &item(&report, "trusted").context("缺少当前恢复项")?["id"];
        let request = json!({"reportId":report["reportId"],"items":[{"id":id,"action":"restore"}]});
        if when != "before-consent" {
            f.home.ok(&["ui-metadata", "plan"], Some(&request))?;
        }
        if when == "after-commit" {
            f.pause_after_business_publish()?;
            f.interrupt(false)?;
        }
        let original = f.swap_closed()?;
        let expected = profile(if when == "after-commit" { "latest" } else { "outside" }, SECRET);
        assert_eq!(read_profile(&original, KEY)?, expected);
        if when == "before-consent" {
            assert!(!f.home.run(&["ui-metadata", "plan"], Some(&request))?.status.success());
        } else {
            f.home.reject(APPLY)?;
        }
        // 拒绝后检查替换前后的两份数据库，不能只核对出错进程的返回码。
        assert_eq!(f.home.json(STATUS)?["pending"], when != "before-consent");
        assert_eq!(read_profile(&f.path, KEY)?, expected);
        assert_eq!(read_profile(&original, KEY)?, expected);
        assert_eq!(f.saved_head()?, f.latest);
    }
    Ok(())
}

#[test]
fn denied_sqlite_commit_is_not_certified_by_an_independent_same_value_write() -> Result {
    for external_target in [true, false] {
        let f = Fixture::new()?;
        if external_target {
            // 先完成内容完全相同的旧计划；它的回执不能为下一笔失败的事务作证。
            f.queue("trusted")?;
            f.home.json(APPLY)?;
            external(&f.path, KEY, &profile("outside", SECRET))?;
        }
        f.queue("trusted")?;
        // DELETE 模式下读事务允许恢复开始写入，但不允许这笔事务最终提交。
        let reader = Connection::open_with_flags(&f.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        reader.execute_batch("BEGIN")?;
        // 读取一行才真正取得共享锁，BEGIN 本身只是声明事务。
        let _locked = profile_bytes(&reader, KEY)?;
        f.home.reject(APPLY)?;
        assert_eq!(read_profile(&f.path, KEY)?, profile("outside", SECRET));
        assert_eq!(f.home.json(STATUS)?["pending"], true);
        close_fixture(reader)?;
        if external_target {
            // 相同目标由第三方写入也不能替本次失败的事务提供发布证明。
            external(&f.path, KEY, &profile("latest", SECRET))?;
            f.home.reject(APPLY)?;
            assert_eq!(f.home.json(STATUS)?["pending"], true);
        } else {
            assert_eq!(f.home.json(APPLY)?["planProgress"]["phase"], "settled");
        }
        assert_eq!(read_profile(&f.path, KEY)?, profile("latest", SECRET));
    }
    Ok(())
}

#[test]
fn metadata_only_consent_binds_the_database_but_does_not_issue_a_business_commit() -> Result {
    for swap in [false, true] {
        let f = Fixture::new()?;
        let report = f.home.check()?;
        // 接纳只更新可信头；即使不写业务行，也必须验证原数据库身份。
        f.home.choose_item(&report, item(&report, "trusted").context("缺少可信记录")?, "accept")?;
        if swap {
            f.swap_closed()?;
            f.home.reject(APPLY)?;
            assert_eq!(f.saved_head()?, f.latest);
        } else {
            assert_eq!(f.home.json(APPLY)?["pending"], false);
            assert_ne!(f.saved_head()?, f.latest);
        }
        assert_eq!(read_profile(&f.path, KEY)?, profile("outside", SECRET));
        // 查询专用事务凭据，确保成功接纳没有冒充一次业务提交。
        let connection = Connection::open_with_flags(&f.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let count: i64 = connection.query_row("SELECT count(*) FROM metadata_recovery_commit", [], |r| r.get(0))?;
        assert_eq!(count, 0);
    }
    Ok(())
}
