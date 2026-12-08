//! 通过正式助手跨进程读取 SQLite 快照，夹具用已保存的清单代表上次成功查询。
//! 所有查询都使用独立 HOME，避免受登录用户的来源配置和缓存影响。

#[path = "../migration_fixture.rs"]
mod migration_fixture;

use super::{app, database, fixture, helper, json, migrate_database, seed_resource_index};
use migration_fixture::{assert_launcher_baseline, seed_legacy};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use tempfile::{TempDir, tempdir};

const EMPTY_SOURCE_LIST: &str = "version=1\nsources=[]\n";

fn catalog(version: &str) -> Value {
    // 清单的内部地址和摘要要留给安装器，界面回执只显示版本。
    json!([{"id":"demo","name":"Demo","versions":[{"id":"demo.1.2","version":version,
        "source":"Demo","arch":rustix::system::uname().machine().to_string_lossy(),
        "size":12,"published":"","prerelease":false,
        "download":{"url":"https://example.test/proton","checksum":"a".repeat(64)}}],"error":null}])
}

// 持有 HOME 直到最后一个助手退出，使独立进程共享磁盘但不共享内存。
struct CachedRemote {
    home: TempDir,
    db: Connection,
}

impl CachedRemote {
    fn source_home(patterns: &[&str]) -> io::Result<TempDir> {
        let home = tempdir()?;
        migrate_database(home.path())?;
        seed_resource_index(home.path())?;
        let resources = home.path().join(".SSMT4-Linux/resource/Proton");
        fs::create_dir_all(&resources)?;
        // 无匹配附件时查询为空。有匹配规则时使用无效的提供方，确定性地产生来源错误。
        let config = format!(
            "version=1\n[[sources]]\nid='demo'\nname='Demo'\nprovider='invalid'\n[sources.assets]\n{arch:?} = {patterns:?}\n",
            arch = rustix::system::uname().machine().to_string_lossy(),
        );
        fixture(&resources.join("sources.toml"), &config)?;
        Ok(home)
    }

    fn new(patterns: &[&str]) -> io::Result<Self> {
        let home = Self::source_home(patterns)?;
        let first = launch_remote(home.path(), &["remote"])?;
        assert_eq!(first[0]["id"], "demo");
        let db = database(home.path()).map_err(io::Error::other)?;
        Ok(Self { home, db })
    }

    fn record(&self) -> io::Result<(Value, i64)> {
        // SQL 到期值和正文获取时间必须一起核对，二者是独立的更新证明。
        let (value, expires_at) = self
            .db
            .query_row("SELECT value, expires_at FROM cache WHERE key = 'catalog:proton'", [], |row| {
                let fields = (row.get::<_, String>(0)?, row.get(1)?);
                Ok(fields)
            })
            .map_err(io::Error::other)?;
        Ok((serde_json::from_str(&value)?, expires_at))
    }

    fn snapshot(&self) -> io::Result<Value> {
        self.record().map(|(snapshot, _)| snapshot)
    }

    fn edit(&self, change: impl FnOnce(&mut Value)) -> io::Result<()> {
        // 保留生产助手生成的指纹，只改变查询之前已提交的夹具快照。
        let mut snapshot = self.snapshot()?;
        change(&mut snapshot);
        // 先完整编码，再替换生产助手已保存的行；编码失败不改变旧快照。
        let written =
            self.db.execute("UPDATE cache SET value = ?1 WHERE key = 'catalog:proton'", params![serde_json::to_string(&snapshot)?]);
        assert_eq!(written.map_err(io::Error::other)?, 1, "夹具必须更新现有缓存行");
        Ok(())
    }

    fn save_legacy(home: &Path, snapshot: &Value) -> io::Result<PathBuf> {
        let file = home.join(".SSMT4-Linux/cache/catalog/proton/catalog.json");
        fs::create_dir_all(file.parent().expect("旧清单路径含父目录"))?;
        fixture(&file, &serde_json::to_string(snapshot)?)?;
        Ok(file)
    }

    fn bootstrap(home: &Path) -> io::Result<()> {
        // 桌面用这个助手初始化存储，不用先进入版本管理页才能搬走旧清单。
        json(app(home, home, "storage-bootstrap").output()?).map(|_| ())
    }

    fn store_snapshot(&self, version: &str) -> io::Result<()> {
        self.edit(|snapshot| {
            let entry = &mut snapshot["catalog"];
            entry["payload"] = catalog(version);
            // 分组的成功时间控制清单中下载地址的寿命，它与清单自身的刷新时间分开判断。
            entry["payload"][0]["fetchedAt"] = entry["fetched_at"].clone();
        })
    }

    fn store_link(&self) -> io::Result<()> {
        self.edit(|snapshot| {
            // 独立解析结果也使用当前来源指纹，但保持自己的获取时间。
            let Value::Object(mut release) = snapshot["catalog"]["payload"][0]["versions"][0].clone() else {
                panic!("先保存测试附件再生成独立链接");
            };
            let Some(Value::Object(download)) = release.remove("download") else {
                panic!("清单中缺少测试下载地址与摘要");
            };
            release.extend(download);
            snapshot["links"]["demo.1.2"] = json!({
                "fetched_at": time::OffsetDateTime::now_utc().unix_timestamp() - 30,
                "lifetime": 86400, "payload": release,
            });
        })
    }

    fn age_catalog(&self, seconds: i64) -> io::Result<()> {
        self.edit(|snapshot| {
            // 只调清单的时间，不等待真实的一天，也不改系统时钟。
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            snapshot["catalog"]["fetched_at"] = json!(now - seconds);
        })
    }

    fn list(&self, args: &[&str]) -> io::Result<Value> {
        launch_remote(self.home.path(), args)
    }
}

fn launch_remote(home: &Path, args: &[&str]) -> io::Result<Value> {
    // PATH 置空，避免测试误用构建机器上的 Python 解释器。
    let result = helper(home, home).env("PATH", "").args(args).output()?;
    json(result)
}

#[test]
fn pulls_survive_restart_and_manual_refresh_renews_expiry() -> Result<(), Box<dyn std::error::Error>> {
    let remote = CachedRemote::new(&[])?;
    remote.age_catalog(60)?;
    remote.store_snapshot("1")?;
    // 同一个 SQLite 观察连接的 data_version 只随其他连接提交而变化。
    let data_version = || remote.db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0));
    let before = data_version()?;
    // 使用新进程查询，证明重新打开仍读取磁盘缓存而非旧进程内存。
    let reopened = remote.list(&["remote"])?;
    let version = &reopened[0]["versions"][0];
    assert_eq!(version["version"], "1");
    let internal_link = version.get("download");
    assert!(internal_link.is_none());
    assert_eq!(data_version()?, before, "缓存命中不能续期或改写数据库");
    // 手动刷新跳过有效缓存，空结果也会写入新的获取时间。
    remote.store_link()?;
    let refreshed = remote.list(&["remote", "--refresh"])?;
    assert_eq!(refreshed[0]["versions"], json!([]));
    let (saved, expires_at) = remote.record()?;
    assert_eq!(saved["links"], json!({}));
    assert_eq!(expires_at, saved["catalog"]["fetched_at"].as_i64().unwrap() + 86400);
    assert!(refreshed[0]["fetchedAt"].as_i64() > reopened[0]["fetchedAt"].as_i64());
    // 只让 SQL 中的到期时间达到边界；JSON 中刚获取的列表也必须回源。
    remote.store_snapshot("2")?;
    let expired_row = remote.db.execute("UPDATE cache SET expires_at = unixepoch() WHERE key = 'catalog:proton'", [])?;
    assert_eq!(expired_row, 1, "只修改该测试已经建立的缓存");
    let expired = remote.list(&["remote"])?;
    assert_eq!(expired[0]["versions"], json!([]));
    Ok(())
}

#[test]
fn failed_refresh_keeps_last_success_and_its_timestamp() -> Result<(), Box<dyn std::error::Error>> {
    let remote = CachedRemote::new(&["{tag}.tar.gz"])?;
    remote.store_snapshot("1")?;
    let first = remote.list(&["remote"])?;
    remote.store_link()?;
    let previous_links = remote.snapshot()?["links"].clone();
    // 同一来源此时无法查询，用户仍可查看上次成功刷新所保存的版本。
    let after = remote.list(&["remote", "--refresh"])?;
    assert_eq!(after[0]["error"], "来源提供方无效", "{after}");
    assert_eq!(after[0]["versions"], first[0]["versions"]);
    assert_eq!(after[0]["fetchedAt"], first[0]["fetchedAt"]);
    let (saved, expires_at) = remote.record()?;
    // 刷新退化不能把另存的安装链接连同保留的版本一起淘汰。
    assert_eq!(saved["links"], previous_links);
    assert_eq!(saved["catalog"]["lifetime"], 300);
    // 五分钟后重查来源不等于缩短整行的 24 小时过期上界。
    let fetched_at = saved["catalog"]["fetched_at"].as_i64().unwrap();
    assert_eq!(expires_at, fetched_at + 86400);
    Ok(())
}

#[test]
fn new_catalog_entry_without_a_tag_is_not_a_legacy_install() -> Result<(), Box<dyn std::error::Error>> {
    let remote = CachedRemote::new(&[])?;
    remote.store_snapshot("")?;
    // V11 收据可以用 ID 兜底。新请求必须在冻结或下载前拒绝，不能悄悄占用那个目录。
    let result = helper(remote.home.path(), remote.home.path()).args(["install", "demo.1.2"]).output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    // 终态摘要只在冻结附件后才有大小。主库没有活动任务，失败也不得产生安装登记。
    let (phase, total_missing, installations, error): (String, bool, u32, String) = remote.db.query_row(
        "SELECT phase,total_bytes IS NULL,(SELECT count(*) FROM managed_installations),error
         FROM install_history WHERE release_id='demo.1.2'",
        [],
        |row| row.try_into(),
    )?;
    assert_eq!((phase.as_str(), total_missing, installations), ("failed", true, 0));
    assert!(error.contains("版本标签不能为空"), "{error}");
    Ok(())
}

#[test]
fn changed_sources_do_not_inherit_catalog_or_links() -> io::Result<()> {
    let remote = CachedRemote::new(&[])?;
    remote.store_snapshot("旧版本")?;
    remote.store_link()?;
    let fingerprint = remote.snapshot()?["fingerprint"].clone();
    // 同一 HOME 保证这个变化来自来源指纹，而不是缓存文件的位置。
    // 即使只是来源被删除，也必须整体淘汰旧指纹下的清单和独立链接。
    fixture(&remote.home.path().join(".SSMT4-Linux/resource/Proton/sources.toml"), EMPTY_SOURCE_LIST)?;
    assert_eq!(remote.list(&["remote"])?, json!([]));
    let next = remote.snapshot()?;
    assert_ne!(next["fingerprint"], fingerprint);
    assert_eq!(next["links"], json!({}));
    Ok(())
}

#[test]
fn manual_rebuild_imports_legacy_snapshot_without_renewing_it() -> Result<(), Box<dyn std::error::Error>> {
    // 复制真实旧格式的清单，但不复制当前助手的数据库。
    let original = {
        let source = CachedRemote::new(&[])?;
        source.age_catalog(60)?;
        source.store_snapshot("旧版离线清单")?;
        source.store_link()?;
        source.snapshot()?
    };
    // 两个 HOME 使用相同来源字节和架构，新库才能命中原快照指纹。
    let home = CachedRemote::source_home(&[])?;
    let file = CachedRemote::save_legacy(home.path(), &original)?;
    rebuild_legacy_database(home.path(), &file)?;
    assert!(!file.try_exists()?);
    let db = database(home.path())?;
    // 验证导入目标确为新基线，而不是就地升级旧库。
    assert_launcher_baseline(&db)?;
    let remote = CachedRemote { home, db };
    let (imported, expiry) = remote.record()?;
    // 旧负载可能缺少可推导的显示字段；保留原始时间和真实安装链接才是迁移合同。
    assert_eq!(imported["catalog"]["fetched_at"], original["catalog"]["fetched_at"]);
    assert_eq!(imported["links"], original["links"]);
    assert_eq!(expiry, original["catalog"]["fetched_at"].as_i64().unwrap() + 86400);
    assert_eq!(remote.list(&["remote"])?[0]["versions"][0]["version"], "旧版离线清单");
    // 若旧文件在提交后尚未解绑，重启只能清理它，不能用它覆盖已经保存的数据库行。
    let home = remote.home.path();
    CachedRemote::save_legacy(home, &json!({"fingerprint":"obsolete","catalog":null,"links":{}}))?;
    CachedRemote::bootstrap(home)?;
    assert!(!file.try_exists()?);
    // 一起重读正文和 SQL 到期值，不能只凭版本展示判断未续期。
    assert_eq!(remote.record()?, (imported, expiry));
    Ok(())
}

fn rebuild_legacy_database(home: &Path, catalog: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let (path, backup) = (home.join(".SSMT4-Linux/config/ssmt4.sqlite3"), home.join("user-backup.sqlite3"));
    fs::remove_file(&path)?;
    seed_legacy(&path, &["baseline"])?;
    // 引导失败前后的两份原件都要保留；只有数据库可用才允许整理旧清单。
    let originals = (fs::read(&path)?, fs::read(catalog)?);
    let diagnostic = CachedRemote::bootstrap(home).unwrap_err().to_string();
    assert!(diagnostic.contains("旧版数据库需要手动重建"), "{diagnostic}");
    assert!(diagnostic.contains("备份并移开原 ssmt4.sqlite3"), "{diagnostic}");
    let retained = (fs::read(&path)?, fs::read(catalog)?);
    assert_eq!(retained, originals);
    // 无法识别的版本在备份及升级之前已被拒绝。
    let entries = fs::read_dir(path.parent().expect("旧库路径含配置目录"))?;
    for entry in entries {
        assert!(!entry?.file_name().as_encoded_bytes().starts_with(b"ssmt4-before-migration-"));
    }
    // 用户先移走旧库并显式建库；旧清单留给下一次资源引导读取。
    let moved = fs::rename(path, &backup);
    moved?;
    migrate_database(home)?;
    CachedRemote::bootstrap(home)?;
    let archived = fs::read(backup)?;
    assert_eq!(archived, originals.0);
    Ok(())
}

#[test]
fn legacy_directory_alias_cannot_redirect_import_or_refresh() -> Result<(), Box<dyn std::error::Error>> {
    let remote = CachedRemote::new(&[])?;
    let file = CachedRemote::save_legacy(remote.home.path(), &remote.snapshot()?)?;
    let original = fs::read(&file)?;
    let dir = file.parent().expect("旧清单路径含父目录");
    let outside = remote.home.path().join("outside");
    let moved = fs::rename(dir, &outside);
    moved?;
    std::os::unix::fs::symlink(&outside, dir)?;
    // 先删除数据库行以实际走导入路径；别名不应被读取、改写或阻塞新查询。
    let removed = remote.db.execute("DELETE FROM cache WHERE key = 'catalog:proton'", [])?;
    assert_eq!(removed, 1, "没有当前记录才会实际尝试导入");
    CachedRemote::bootstrap(remote.home.path())?;
    let count: i64 = remote.db.query_row("SELECT count(*) FROM cache", [], |row| row.get::<_, i64>(0))?;
    // 启动既没有读入链接外的旧缓存，也没有用同一别名创建新条目。
    assert_eq!(count, 0);
    assert_eq!(remote.list(&["remote", "--refresh"])?[0]["versions"], json!([]));
    let after = fs::read(outside.join("catalog.json"))?;
    assert_eq!(after, original);
    assert!(dir.symlink_metadata()?.is_symlink());
    Ok(())
}
