//! 用同一批真实发布的资源证明启停、主动校验和逐包故障的边界。
mod fixture;
mod settlement;

use super::business_db::{close_fixture, db};
use crate::{Result, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use fixture::{Fixture, GAMES, PACKAGE_FILES, PROGRAM, digest};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

const PACKAGE_KIND: &str = "local-game-package";
const TREE: (&str, &str) = ("resource-manifests", "tree");
const PROGRAM_KEY: (&str, &str) = ("program-sources", "program");
const FIRST: (&str, &str) = (PACKAGE_KIND, GAMES[0]);
const SECOND: (&str, &str) = (PACKAGE_KIND, GAMES[1]);
const KEYS: [(&str, &str); 4] = [TREE, PROGRAM_KEY, FIRST, SECOND];
const BUSY: &str = "dataRecovery.reason.resourceBusy";
const RESOURCE_HEADS_SQL: &str = "SELECT kind,key,generation,current FROM heads WHERE kind IN (?1,?2,?3) ORDER BY kind,key";

// 只匹配正式可信头；同键的备份或匿名故障不能代替原登记。
fn row<'a>(report: &'a Value, (kind, key): (&str, &str)) -> &'a Value {
    report["items"]
        .as_array()
        .expect("校验报告缺少条目")
        .iter()
        .find(|item| item["kind"] == kind && item["key"] == key && item["source"] == "trusted")
        .unwrap_or_else(|| panic!("校验报告缺少 {kind}/{key}：{report}"))
}

// 本地化文案可能变化：稳定原因和状态必须一起匹配，代次不因比较而改变。
fn assert_resource(item: &Value, generation: i64, reason: Option<&str>) {
    let state = if reason.is_some() { "runtime-pending" } else { "consistent" };
    assert_eq!(item["state"], state, "{item}");
    assert_eq!(item["generation"], generation, "{item}");
    assert_eq!(item["reason"], json!(reason), "{item}");
    assert_eq!(item["fields"], json!([]), "{item}");
    assert_eq!(item["actions"], json!([]), "{item}");
}

fn assert_resources(report: &Value, reason: Option<&str>) {
    assert_eq!(report["mode"], "normal", "{report}");
    // 浏览器握手、缓存状态和主动检查必须对同一把锁给出相同复查许可。
    assert_eq!(report["resourcePending"], reason == Some(BUSY), "{report}");
    for key in KEYS {
        assert_resource(row(report, key), 1, reason);
    }
}

// 保留读取已发布状态和主动比较的区别，避免把后者伪装成自动复查。
fn status(f: &Fixture) -> Result<Value> {
    f.json(&["ui-metadata", "status"], None)
}

fn check(f: &Fixture) -> Result<Value> {
    f.json(&["ui-metadata", "check"], None)
}

// 查实际业务登记，而非从当前目录临时拼接的游戏列表。
fn assert_only_bundled_games(f: &Fixture) -> Result {
    let db = Connection::open_with_flags(f.home.root().join("config/ssmt4.sqlite3"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .context("只读打开首次引导建立的业务库")?;
    // 随包资源登记不能代替本体安装或导入。读取两类登记的实数，不只看首页列表。
    let sql = "SELECT id, (SELECT count(*) FROM game_installations) + (SELECT count(*) FROM game_directory_imports)
               FROM game_resources ORDER BY id";
    let mut query = db.prepare(sql).context("读取随包资源及本体登记")?;
    let games = query.query_map([], |r| r.try_into()).context("枚举已登记的游戏资源")?;
    assert_eq!(games.collect::<rusqlite::Result<Vec<(String, i64)>>>()?, GAMES.map(|id| (id.to_owned(), 0)));
    Ok(())
}

#[derive(Debug, PartialEq)]
struct Trusted {
    key: (String, String),
    generation: i64,
    digest: String,
    bytes: Vec<u8>,
}

// 同时比较头指针、代次和实际归档字节；未播种时连空指针头也不能出现。
fn resource_heads(f: &Fixture) -> Result<Vec<Trusted>> {
    let index = f.home.index()?;
    let mut query = index.prepare(RESOURCE_HEADS_SQL).context("查询资源可信头")?;
    let rows = query.query_map((TREE.0, PROGRAM_KEY.0, PACKAGE_KIND), |r| r.try_into()).context("枚举资源可信头")?;
    rows.map(|r| {
        let (kind, key, generation, sha): (String, String, i64, String) = r.context("读取资源可信头及其摘要")?;
        let bytes = read_fixture(f.home.metadata().join("objects").join(&sha))?;
        assert_eq!(sha, digest(&bytes), "{kind}/{key} 的可信对象摘要");
        Ok(Trusted { key: (kind, key), generation, digest: sha, bytes })
    })
    .collect()
}

fn live_files(f: &Fixture) -> Result<Vec<Vec<u8>>> {
    let root = f.resources();
    // 总索引、账本和每个包的交付正文均以文件原字节为准。
    let packages = GAMES.into_iter().flat_map(|game| {
        let package = root.join("Game").join(game);
        PACKAGE_FILES.map(|file| package.join(file))
    });
    ["resource/sources.toml", "resource/package.toml", PROGRAM]
        .into_iter()
        .map(|file| root.join(file))
        .chain(packages)
        .map(read_fixture)
        .collect()
}

fn lock(path: &Path) -> Result<File> {
    let directory = File::open(path).with_context(|| format!("打开资源锁目录 {}", path.display()))?;
    directory.try_lock().with_context(|| format!("独占测试资源目录 {}", path.display()))?;
    Ok(directory)
}

fn ordinary_session(f: &Fixture, session: fixture::Session<'_>) -> Result {
    // 页面只提交本轮真实协议的读数，重开也必须重新核对。
    let start = session.observe("start")?;
    assert_resources(&start, None);
    assert_eq!(start["interrupted"], false, "{start}");
    assert_close(f, &session.finish()?, None)
}

// 页面封存与宿主完成退出是两个阶段，等真正确认再读取本轮标记。
fn assert_close(f: &Fixture, sealed: &Value, reason: Option<&str>) -> Result {
    assert_resources(sealed, reason);
    let closed = status(f)?;
    assert_resources(&closed, reason);
    assert_eq!(closed["sessionId"], sealed["sessionId"]);
    assert_eq!(closed["clean"], reason.is_none(), "{closed}");
    // 即使资源未完成校验，带回执的关窗仍应结束本轮，不能保留中断标记。
    let dirty: String =
        f.home.index()?.query_row("SELECT value FROM state WHERE name='dirty'", [], |r| r.get(0)).context("读取退出标记")?;
    assert_eq!(dirty, "false");
    Ok(())
}

fn busy_sessions(f: &Fixture) -> Result {
    let session = f.session()?;
    assert_resources(&session.observe("start")?, Some(BUSY));
    assert_resources(&check(f)?, Some(BUSY));
    assert_resources(&status(f)?, Some(BUSY));
    assert_close(f, &session.finish()?, Some(BUSY))?;

    // 无活动窗口时走手动校验的独占布局路径，不代替 Chromium 构造离线观测。
    assert_resources(&f.json(&["ui-metadata", "check", "--browser-unavailable"], None)?, Some(BUSY));
    f.desktop()?;
    assert_resources(&status(f)?, Some(BUSY));
    Ok(())
}

// 只锁子目录时不能把其他资源兄弟项都推迟。
fn program_lock_is_local(f: &Fixture) -> Result {
    let held = lock(&f.resources().join("SSMT4-Linux"))?;
    let report = check(f)?;
    assert_eq!(report["mode"], "normal", "{report}");
    assert_resource(row(&report, PROGRAM_KEY), 1, Some(BUSY));
    for key in [TREE, FIRST, SECOND] {
        assert_resource(row(&report, key), 1, None);
    }
    drop(held);
    assert_resources(&status(f)?, None);
    Ok(())
}

// 真实故障阻止整组被称为一致，却不应改写其他游戏的条目。
fn assert_only_first_fault(report: &Value, state: &str) {
    assert_eq!(report["mode"], "recovery", "{report}");
    for key in [TREE, PROGRAM_KEY, SECOND] {
        assert_resource(row(report, key), 1, None);
    }
    let first = row(report, FIRST);
    assert_eq!(first["state"], state, "{first}");
    assert_eq!(first["generation"], 1, "{first}");
    let packages = report["items"].as_array().expect("校验报告缺少条目").iter().filter(|r| r["kind"] == PACKAGE_KIND);
    assert_eq!(packages.count(), 2, "不能为同一已知坏包再生成匿名行：{report}");
}

fn assert_real_faults(f: &Fixture) -> Result {
    // 先确认仅有浏览器读数等待；这个原因不能触发资源状态读取中的复查。
    let browser_pending = f.json(&["ui-metadata", "check", "--browser-unavailable"], None)?;
    let bookmark = row(&browser_pending, ("browser-bookmarks", &digest(b"file://")));
    assert_eq!(bookmark["state"], "runtime-pending", "{bookmark}");
    assert_ne!(bookmark["reason"], BUSY, "{bookmark}");
    assert_resources(&browser_pending, None);

    let folder = f.resources().join("Game").join(GAMES[0]);
    let config = folder.join("sources.toml");
    let original = fs::read_to_string(&config).context("读取待改写的交付配置")?;
    // 同长度的有效 TOML、同一个 ID；只有实际交付摘要不再匹配。
    let changed = original.replace("game='alpha'", "game='Alpha'");
    assert_ne!(changed, original);
    write_fixture(&config, &changed)?;
    assert_resources(&status(f)?, None);
    let report = check(f)?;
    assert_only_first_fault(&report, "unavailable");
    let invalid = row(&report, FIRST);
    assert_ne!(invalid["reason"], BUSY, "{invalid}");
    assert!(invalid["reason"].is_string(), "{invalid}");
    assert_eq!(invalid["fields"], json!([]), "不可读的值不能列成已知差异：{invalid}");
    assert!(!invalid["actions"].as_array().expect("校验报告缺少动作").contains(&json!("accept")), "{invalid}");
    assert_eq!(read_fixture(&config)?, changed.as_bytes());

    // 挪走完整目录才是可证实的包缺失，区别于同目录中交付正文坏摘要。
    move_fixture(folder, f.distribution.path().join("removed-package"))?;
    let report = check(f)?;
    assert_only_first_fault(&report, "missing");
    assert_ne!(row(&report, FIRST)["reason"], BUSY);
    Ok(())
}

#[test]
fn bundled_games_recover_after_resource_lock_and_identify_real_faults() -> Result {
    let f = Fixture::new()?;
    let first = f.session()?;
    // 用正式入口发布程序源，供后续区分总根与局部锁。
    f.json(&["ui-version", "edit"], None)?;
    assert_only_bundled_games(&f)?;
    ordinary_session(&f, first)?;
    // 原始现场从真实首启取得，不预填任何 SQLite 可信头。
    let heads = resource_heads(&f)?;
    let files = live_files(&f)?;
    ordinary_session(&f, f.session()?)?;

    // 业务写者锁住的就是此目录 inode；不在命令返回之前归还锁。
    let held = lock(&f.resources())?;
    busy_sessions(&f)?;
    assert_eq!(live_files(&f)?, files);
    assert_eq!(resource_heads(&f)?, heads);
    drop(held);
    // 状态读取必须重新比较已解锁的资源，不能沿用上一轮的等待回执。
    assert_resources(&status(&f)?, None);

    let session = f.session()?;
    assert_resources(&session.observe("start")?, None);
    assert_resources(&check(&f)?, None);
    program_lock_is_local(&f)?;
    assert_real_faults(&f)?;
    // 手动检查只报告故障，不能接纳改动或移除可信头。
    assert_eq!(resource_heads(&f)?, heads);
    session.finish()?;
    Ok(())
}

#[test]
fn first_native_bootstrap_defers_locked_resources_without_adopting_manual_reads() -> Result {
    // 使用新的布局和新资源根，不继承前一轮已有头的退让状态。
    let f = Fixture::new()?;
    // 在空 HOME 固定真实布局。首个业务引导仍在下方持锁时进行。
    let layout = f.json(&["ui-storage", "set", "data"], None)?;
    assert_eq!(layout["pending"], false, "{layout}");
    // 只造锁所需的目录，不预填业务库、台账、配置或任何资源数据。
    fs::create_dir_all(f.resources()).context("创建首启待锁的空资源根")?;
    let held = lock(&f.resources())?;
    f.desktop()?;
    let report = status(&f)?;
    assert_eq!(report["mode"], "normal", "{report}");
    assert_resource(row(&report, ("resource", "*")), 0, Some(BUSY));
    assert_eq!(report["clean"], false, "{report}");
    assert!(resource_heads(&f)?.is_empty());
    let contents = fs::read_dir(f.resources()).context("查看仍持锁的活动资源根")?;
    assert_eq!(contents.count(), 0, "锁尚未归还时不能播种");

    // 模拟写者放入未登记的有效交付包。没经过正式引导，能读到它也不能认可为可信。
    let delivered = f.distribution.path().join("resource/Game").join(GAMES[0]);
    let games = f.resources().join("Game");
    fs::create_dir(&games).context("创建未登记包的活动目录")?;
    let unverified = games.join(GAMES[0]);
    move_fixture(&delivered, &unverified)?;
    drop(held);
    let compared = check(&f)?;
    let package = row(&compared, FIRST);
    assert_eq!(package["state"], "added", "{package}");
    assert_eq!(package["generation"], 0, "{package}");
    assert!(resource_heads(&f)?.is_empty());

    // 放回分发位置，再由真正的下一轮原生引导发布两份合法拷贝。
    move_fixture(unverified, delivered)?;
    let session = f.session()?;
    let start = session.observe("start")?;
    assert_eq!(start["mode"], "normal", "{start}");
    for key in [TREE, FIRST, SECOND] {
        assert_resource(row(&start, key), 1, None);
    }
    assert_only_bundled_games(&f)?;
    session.finish()?;
    assert_eq!(status(&f)?["clean"], true);
    Ok(())
}

#[test]
#[ignore = "requires private user and mount namespaces"]
fn nested_read_only_resource_target_blocks_mixed_plan_before_database_commit() -> Result {
    const TEST: &str = "packaged_resources::nested_read_only_resource_target_blocks_mixed_plan_before_database_commit";
    const PARENT: &str = "SSMT4_TEST_RESOURCE_PARENT_MOUNT_NAMESPACE";
    // 子进程必须验证确实换了挂载命名空间，再触碰测试挂载点。
    let namespace = fs::read_link("/proc/self/ns/mnt")?;
    if let Some(parent) = std::env::var_os(PARENT) {
        assert_ne!(namespace.as_os_str(), parent.as_os_str());
        return readonly_resource_plan();
    }
    // 子进程退出时由内核回收挂载，当前进程不持有测试卷的挂载变化。
    let scratch = tempfile::tempdir()?;
    let output = Command::new("unshare")
        .args(["--user", "--map-current-user", "--keep-caps", "--mount", "--propagation", "private", "--"])
        .arg(std::env::current_exe()?)
        .args(["--ignored", "--exact", TEST])
        .env(PARENT, namespace)
        .env("TMPDIR", scratch.path())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

fn readonly_resource_plan() -> Result {
    let mut f = Fixture::new()?;
    // 只有夹具进程能管理挂载，助手不能修改挂载或绕过目录权限。
    let helper = f.distribution.path().join("unprivileged-host");
    symlink(&f.home.1, f.distribution.path().join("host"))?;
    write_fixture(
        &helper,
        b"#!/bin/sh\nexec setpriv --bounding-set=-all --inh-caps=-all --ambient-caps=-all --no-new-privs -- \"${0%/*}/host\" \"$@\"\n",
    )?;
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
    f.home.1 = helper;
    let first = f.session()?;
    f.json(&["ui-version", "edit"], None)?;
    ordinary_session(&f, first)?;

    let profile = ("game_launch_profiles", GAMES[0]);
    // 混合计划的数据库项排在只读资源之前，以捕捉先提交数据库的错误。
    f.json(&["ui-game-profile", "save", profile.1], Some(&json!({"info":{"name":"trusted"}})))?;
    let database = db(&f.home);
    let writer = Connection::open(&database)?;
    let changed =
        writer.execute("UPDATE game_launch_profiles SET profile=?1 WHERE game_id=?2", (r#"{"info":{"name":"outside"}}"#, profile.1))?;
    assert_eq!(changed, 1);
    close_fixture(writer)?;
    let name = || -> Result<String> {
        let reader = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let sql = "SELECT json_extract(profile, '$.info.name') FROM game_launch_profiles WHERE game_id=?1";
        let name = reader.query_row(sql, [profile.1], |r| r.get(0)).context("读取混合恢复测试的活动业务配置名")?;
        Ok(name)
    };

    // 只将程序来源所在子目录设为只读，根目录仍可写，因此必须核对真正目标。
    let program = f.resources().join(PROGRAM);
    let outside = b"version = '2.0.0'\nsources = []\n";
    write_fixture(&program, outside)?;
    let directory = program.parent().context("缺少程序来源目录")?;
    let bind = Command::new("mount").arg("--bind").arg(directory).arg(directory).output()?;
    assert!(bind.status.success(), "{}", String::from_utf8_lossy(&bind.stderr));
    let remount = Command::new("mount").args(["-o", "remount,bind,ro"]).arg(directory).output()?;
    assert!(remount.status.success(), "{}", String::from_utf8_lossy(&remount.stderr));
    let refused = fs::OpenOptions::new().write(true).open(&program).unwrap_err();
    assert_eq!(refused.raw_os_error(), Some(libc::EROFS));

    // 每次挑选前重新检查；取消后不能重用已经废弃的报告和步骤。
    let queue = |keys: &[(&str, &str)]| -> Result<Value> {
        let report = check(&f)?;
        let items: Vec<_> = keys.iter().map(|&key| json!({"id":row(&report, key)["id"],"action":"restore"})).collect();
        f.json(&["ui-metadata", "plan"], Some(&json!({"reportId":report["reportId"],"items":items})))
    };
    queue(&[profile, PROGRAM_KEY])?;
    f.home.reject(&["ui-metadata", "apply"])?;
    let blocked = status(&f)?;
    assert_eq!(blocked["planProgress"]["phase"], "queued", "{blocked}");
    assert_eq!(blocked["planProgress"]["blocker"], "dataRecovery.reason.targetReadOnly", "{blocked}");
    assert_eq!(name()?, "outside");
    assert_eq!(read_fixture(&program)?, outside);

    // 未选的只读资源目录不能拦住独立的数据库恢复。
    f.json(&["ui-metadata", "cancel"], None)?;
    queue(&[profile])?;
    f.json(&["ui-metadata", "apply"], None)?;
    assert_eq!(name()?, "trusted");
    assert_eq!(read_fixture(&program)?, outside);

    let unmount = Command::new("umount").arg(directory).output()?;
    assert!(unmount.status.success(), "{}", String::from_utf8_lossy(&unmount.stderr));
    queue(&[PROGRAM_KEY])?;
    let restored = f.json(&["ui-metadata", "apply"], None)?;
    assert_eq!(row(&restored, PROGRAM_KEY)["state"], "consistent", "{restored}");
    Ok(())
}
