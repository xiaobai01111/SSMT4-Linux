//! 真实会话握手和离线请求共用临时档案；用离线进程的请求记录判断路径，不靠计时。
#[path = "browser_data.rs"]
mod browser_data;
#[path = "browser_history.rs"]
mod browser_history;
#[path = "browser_mod_import.rs"]
mod browser_mod_import;
#[path = "browser_session_fixture.rs"]
mod browser_session_fixture;
#[path = "browser_source_startup.rs"]
mod browser_source_startup;
#[path = "profile_rebuild.rs"]
mod profile_rebuild;
use super::{Home, Result, home_games, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use browser_session_fixture::{Session, assert_pending, bookmark, browser_home, digest, key, records, requests, seed_origin};
use serde_json::{Value, json};
use std::fs;

const STATIC: &str = "file://";
const LOOPBACK: &str = "http://127.0.0.1:4173";
const KIND: &str = "browser-bookmarks";

#[test]
fn explicit_offline_check_preserves_queued_plan_and_revalidates_browser_selection() -> Result {
    let home = browser_home()?;
    // 先同时建立可信原生配置和书签；后续离线校验只更新报告。
    let original = records("原书签");
    let live = Session::normal(&home, LOOPBACK)?;
    live.verify_start(&original)?;
    home.json(&["ui-preferences", "home-games", "select", "first"])?;
    live.finish(Some(&original))?;

    // 临时窗口仍持布局租约；取回同一个档案 inode 后才能脱离它的临时 Chromium 数据。
    let profile = home.profile();
    let stored = home.0.path().join("original-profile");
    let sentinel = profile.join("IndexedDB/archive-data");
    write_fixture(&sentinel, b"original Chromium bytes")?;
    move_fixture(&profile, &stored)?;
    let restricted = Session::start(&home, LOOPBACK)?;
    assert_eq!(restricted.hello["mode"], "recovery");
    let check = || home.json(&["ui-metadata", "check-browser-offline"]);
    assert_eq!(check()?, json!({"outcome":"unavailable"}));
    move_fixture(&stored, &profile)?;
    let index = rusqlite::Connection::open(home.metadata().join("index.sqlite3"))?;
    let recorded = index.execute(
        "INSERT INTO state VALUES('browserRecoveryOrigin', ?1) ON CONFLICT(name) DO UPDATE SET value=excluded.value",
        [json!(LOOPBACK).to_string()],
    )?;
    assert_eq!(recorded, 1);
    drop(index);

    let edited = super::replace_first_game(&fs::read_to_string(home.conf())?, "second");
    write_fixture(home.conf(), &edited)?;
    let shared = home.check()?;
    let reason = "dataRecovery.reason.browserOfflineRequired";
    assert_eq!(bookmark(&shared, LOOPBACK)["reason"], reason);
    home.choose_item(&shared, home_games(&shared), "restore")?;
    let status = || home.json(&["ui-metadata", "status"]);
    let queued = status()?["planProgress"].clone();
    assert_eq!(queued["phase"], "queued");
    let versions = || home.head_versions(KIND, &key(LOOPBACK));
    let trusted = versions()?;

    // 原窗口和离线操作竞争同一目录锁；争用期间不运行探查或覆盖报告。
    let held = fs::File::open(&profile)?;
    held.try_lock()?;
    assert_eq!(check()?, json!({"outcome":"busy"}));
    assert_eq!(status()?["reportId"], shared["reportId"]);
    assert!(!home.0.path().join("browser-requests").exists());
    drop(held);

    let partial = check()?;
    assert_eq!(partial["outcome"], "partial", "{partial}");
    assert_eq!(bookmark(&partial["report"], LOOPBACK)["reason"], reason);
    assert_eq!(partial["report"]["planProgress"], queued);
    // 补全离线读数后仍使用同一份待办，不能因报告更新重新排队。
    let source = home.0.path().join("browser-loopback.json");
    let changed = records("离线现场有变化");
    write_fixture(&source, changed.to_string())?;
    let checked = check()?;
    assert_eq!(checked["outcome"], "checked", "{checked}");
    let report = &checked["report"];
    let row = bookmark(report, LOOPBACK);
    assert_eq!(row["state"], "changed");
    assert_eq!(status()?["reportId"], report["reportId"]);
    assert_eq!(report["planProgress"], queued);
    assert_eq!(versions()?, trusted);
    assert_eq!(fs::read_to_string(home.conf())?, edited);
    assert_eq!(read_fixture(&sentinel)?, b"original Chromium bytes");

    // 显式取消旧队列后，新的选择仍需按同一报告 ID 重新核对书签内容。
    home.json(&["ui-metadata", "cancel"])?;
    let selection = json!({"reportId":report["reportId"],"items":[{"id":row["id"],"action":"restore"}]});
    write_fixture(&source, records("新改动使确认过期").to_string())?;
    let stale = home.run(&["ui-metadata", "plan"], Some(&selection))?;
    assert!(!stale.status.success());
    let error = String::from_utf8_lossy(&stale.stderr);
    assert!(error.contains("报告已过期"), "{error}");
    assert_eq!(status()?["pending"], false);
    write_fixture(&source, changed.to_string())?;
    home.ok(&["ui-metadata", "plan"], Some(&selection))?;
    assert_eq!(status()?["planProgress"]["phase"], "queued");
    assert!(requests(&home)?.iter().all(|request| request["page"] == LOOPBACK && request["change"].is_null()));
    assert_eq!(versions()?, trusted);
    restricted.finish(None)
}

#[test]
fn sealed_browser_read_does_not_clean_shutdown_after_profile_replacement() -> Result {
    let home = browser_home()?;
    let session = Session::start(&home, LOOPBACK)?;
    assert_eq!(session.hello["mode"], "normal", "{}", session.hello);
    let profile = home.profile();
    fs::create_dir_all(profile.join("IndexedDB"))?;
    let original = records("authorized profile");
    session.verify_start(&original)?;
    session.observe("close", &original)?;
    let trusted = home.current_digest(KIND, &key(LOOPBACK))?;
    assert!(trusted.is_some());

    let held = home.0.path().join("held-profile");
    move_fixture(&profile, &held)?;
    fs::create_dir(&profile)?;
    let sentinel = profile.join("Preferences");
    write_fixture(&sentinel, b"{\"replacement\":true}")?;

    // 页面已经封存，只有真实关闭收尾能发现最后一程换档案。
    assert!(!session.exit_after_seal()?.success());
    let index = home.index()?;
    let bool_state = |key: &str| index.query_row("SELECT value FROM state WHERE name=?", [key], |r| r.get::<_, String>(0));
    // 换档案后即使有封存读数也必须保持上轮未正常关闭的标记。
    assert_eq!(bool_state("dirty")?, "true");
    assert_eq!(bool_state("clean")?, "false");
    assert_eq!(home.current_digest(KIND, &key(LOOPBACK))?, trusted);
    assert_eq!(read_fixture(sentinel)?, b"{\"replacement\":true}");
    assert!(held.join("IndexedDB").is_dir());
    Ok(())
}

#[test]
fn ordinary_start_defers_history_and_current_change_reopens_in_recovery() -> Result {
    let home = browser_home()?;
    let changed = records("历史现场变化");
    // 上一轮保留有差异的读数，但下一轮不能沿用为当前证据。
    seed_origin(&home, STATIC, (&records("静态书签"), &changed))?;
    let old = home.json(&["ui-metadata", "status"])?;
    assert_eq!(bookmark(&old, STATIC)["state"], "changed");
    let static_key = key(STATIC);
    let static_head = || home.current_digest(KIND, &static_key);
    let trusted = static_head()?.context("静态书签应仍有可信内容")?;

    // 换一轮登记回环来源，不让两种来源在一次在线握手中同时刷新。
    let original = records("回环书签");
    seed_origin(&home, LOOPBACK, (&original, &original))?;

    let current = Session::normal(&home, LOOPBACK)?;
    // 只读本轮发布回执；主动复查可能合法启动离线进程，不能混入启动断言。
    let report = home.json(&["ui-metadata", "status"])?;
    for origin in [STATIC, LOOPBACK] {
        assert_pending(&report, origin);
    }
    let trace = home.0.path().join("browser-requests");
    assert!(!trace.exists(), "普通会话在握手前不能启动离线进程");

    // 当前页实际变化才应触发恢复，不能拿历史来源的空观测填补当前来源。
    let changed = current.observe("start", &records("外部修改"))?;
    assert_eq!(changed["mode"], "recovery");
    assert_eq!(bookmark(&changed, LOOPBACK)["state"], "changed");
    assert_pending(&changed, STATIC);
    assert_eq!(static_head()?.as_deref(), Some(trusted.as_str()));
    assert!(!trace.exists(), "当前来源交由在线握手核验，不需要离线进程");

    // 未通过启动握手的页面不会提交关闭观测；离线进程也没有可读的现场。
    current.finish(None)?;
    let restricted = Session::start(&home, LOOPBACK)?;
    assert_eq!(restricted.hello["mode"], "recovery", "{}", restricted.hello);
    // 离线读不到也不能再次开放原档案，避免普通窗口反复重启。
    assert_ne!(restricted.hello["profile"], json!(home.profile()));
    assert_eq!(static_head()?, Some(trusted));
    restricted.finish(None)
}

fn confirm_restore(home: &Home, original: &Value, changed: &Value) -> Result<Vec<u8>> {
    let session = Session::normal(home, LOOPBACK)?;
    session.verify_start(original)?;
    home.json(&["ui-preferences", "home-games", "select", "first"])?;
    let before = fs::read_to_string(home.conf())?;
    let native_change = super::replace_first_game(&before, "second");
    write_fixture(home.conf(), &native_change)?;
    let report = session.observe("check", changed)?;
    // 原生项在前：若未做整批预检，会先错误地改写原生文件。
    let plan = json!({"reportId":report["reportId"],"items":[
        {"id":home_games(&report)["id"],"action":"restore"},
        {"id":bookmark(&report, LOOPBACK)["id"],"action":"restore"}
    ]});
    home.ok(&["ui-metadata", "plan"], Some(&plan))?;
    // 窗口仍持有租约时，明确提交不能直接运行独占写入。
    home.reject(&["ui-metadata", "apply"])?;
    session.finish(Some(changed))?;
    Ok(native_change.into_bytes())
}

fn assert_restored_requests(calls: &[Value], original: &Value, changed: &Value) {
    // 完整独占扫描也读取未选择的历史静态来源，而不是把旧在线回执拿来当现场。
    assert!(
        calls.iter().any(|request| request["page"].as_str().is_some_and(|page| page.starts_with(STATIC)) && request["change"].is_null()),
        "{calls:?}"
    );
    let expected = json!({"role":"bookmarks","before":changed["records"]["bookmarks"],"after":original["records"]["bookmarks"]});
    // 预检和回写必须使用同样的前态和目标；只有预检带只读标志。
    let mut verify = expected.clone();
    verify["verifyOnly"] = json!(true);
    let loopback = calls.iter().filter(|request| request["page"] == LOOPBACK).take(3).map(|request| &request["change"]);
    assert!(loopback.eq([&Value::Null, &verify, &expected]), "回环页未按顺序读、预检和回写：{calls:?}");
}

#[test]
fn confirmed_restore_requires_fresh_exclusive_browser_evidence() -> Result {
    let home = browser_home()?;
    let home_dir = home.0.path();
    let original = records("可信回环书签");
    let changed = records("待还原回环书签");
    let static_records = records("静态书签");
    seed_origin(&home, STATIC, (&static_records, &static_records))?;
    let native_change = confirm_restore(&home, &original, &changed)?;
    let trace = home_dir.join("browser-requests");
    assert!(!trace.exists(), "在线确认不能提前打开离线档案");

    let source = home_dir.join("browser-loopback.json");
    // 明确不可读与完整空集合是两种不同的现场，前者不授权任何覆盖。
    let unreadable = json!({"records":{},"unreadable":["bookmarks"],"credentials":[]}).to_string();
    write_fixture(home_dir.join("browser-static.json"), static_records.to_string())?;
    write_fixture(&source, &unreadable)?;
    let rejected = Session::start(&home, LOOPBACK)?;
    // 普通逐项待办未通过复核，不等于活动 Chromium 目录已丢失；保留正常档案路径。
    assert_eq!(rejected.hello["mode"], "normal");
    assert_eq!(rejected.hello["profile"], json!(home.profile()));
    assert_eq!(home.json(&["ui-metadata", "status"])?["pending"], true);
    let denied = requests(&home)?;
    assert!(denied.iter().any(|request| request["page"] == LOOPBACK && request["change"].is_null()), "{denied:?}");
    assert!(denied.iter().all(|request| request["change"].is_null() || request["change"]["verifyOnly"] == true), "{denied:?}");
    // 同批原生项也不得先行发布，不能只检查书签没有被改写。
    assert_eq!(read_fixture(home.conf())?, native_change);
    assert_eq!(fs::read_to_string(&source)?, unreadable);
    rejected.finish(None)?;

    // 恢复现场读取后重试同一份确认；读、只读预检、写入必须按顺序发生。
    fs::remove_file(trace)?;
    write_fixture(&source, changed.to_string())?;
    write_fixture(home_dir.join("browser-restored.json"), original.to_string())?;
    let restored = Session::normal(&home, LOOPBACK)?;
    assert_restored_requests(&requests(&home)?, &original, &changed);
    assert_eq!(serde_json::from_slice::<Value>(&read_fixture(&source)?)?, original);
    assert_eq!(home.json(&["ui-preferences", "home-games"])?["selected"], "first");
    assert_eq!(home.json(&["ui-metadata", "status"])?["pending"], false);
    restored.verify_start(&original)?;
    restored.finish(Some(&original))
}

#[test]
fn unavailable_recovery_repository_neither_blocks_a_healthy_profile_nor_recreates_a_missing_database() -> Result {
    let h = Home::new()?;
    let first = h.json(&["metadata-session"])?;
    let profile = h.profile();
    assert_eq!(first["profile"], json!(profile));
    write_fixture(profile.join("Preferences"), b"{}")?;
    // 不碰真实 Electron 会话：该标记只代表独立 HOME 中已经存在的 Chromium 档案。
    move_fixture(h.metadata(), h.0.path().join("archived-metadata"))?;
    let healthy = h.json(&["metadata-session"])?;
    assert_eq!(healthy["profile"], first["profile"]);
    // 仍允许使用已核实的原档案，但没有恢复库就不能继续采集可信读数。
    assert_eq!(healthy["mode"], "normal");
    assert_eq!(healthy["observeBrowser"], false);
    assert_eq!(healthy["databaseReady"], true);
    // 握手仅通知页面读取报告；恢复库故障不占用独立启动错误的 reason。
    assert_eq!(healthy["reportAttention"], true, "{healthy}");
    assert!(healthy["reason"].is_null(), "{healthy}");
    let report = h.check()?;
    let repository = report["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == "repository"))
        .context("校验报告缺少恢复库诊断")?;
    assert_eq!(repository["kind"], "metadata", "{report}");
    assert_eq!(repository["state"], "unavailable", "{report}");
    assert!(repository["reason"].as_str().is_some_and(|reason| reason.contains("恢复库")), "{report}");
    // 恢复库不可用和业务库缺失应分别报告，前者不能授权创建新的业务库。

    let db = h.root().join("config/ssmt4.sqlite3");
    // 连观察性助手和单独的存储引导都不能把空路径重新登记为业务库。
    move_fixture(&db, h.0.path().join("old.sqlite3"))?;
    for args in
        [&[][..], &["storage-bootstrap"], &["resource-update", "status"], &["ui-proton", "local"], &["ui-game-profile", "read", "demo"]]
    {
        h.reject(args)?;
        assert!(!db.try_exists()?);
    }
    let degraded = h.json(&["metadata-session"])?;
    assert_eq!(degraded["profile"], first["profile"]);
    assert_eq!(degraded["databaseReady"], false);
    assert!(degraded["reason"].as_str().is_some_and(|reason| reason.contains("业务数据库缺失")));
    assert!(!db.try_exists()?);
    Ok(())
}

#[test]
fn fixed_profile_survives_missing_index_and_replaced_data_root() -> Result {
    let h = browser_home()?;
    h.bind_roots()?;
    let active = h.0.path().join("active");
    fs::create_dir(&active)?;
    h.json(&["ui-storage", "set", "data", active.to_str().context("夹具路径不是 UTF-8")?])?;
    assert_eq!(h.json(&["storage-bootstrap"])?["active"]["data"], json!(active));
    // 从真正的旧数据位置升级，避免用预先存在的固定档案绕过迁移。
    fs::create_dir(active.join("electron"))?;
    write_fixture(active.join("electron/Preferences"), b"{\"original\":true}")?;
    assert_eq!(h.json(&["metadata-session"])?["profile"], json!(h.profile()));
    assert_eq!(read_fixture(h.profile().join("Preferences"))?, b"{\"original\":true}");
    move_fixture(h.metadata(), h.0.path().join("archived-metadata"))?;
    // 固定索引不可用时仍能重用已落盘的浏览器数据，但不能重新绑定业务库。
    assert_eq!(h.json(&["metadata-session"])?["profile"], json!(h.profile()));
    let parked = h.0.path().join("parked");
    move_fixture(&active, &parked)?;
    // 新目录也有可读 Chromium 文件，不能仅凭路径存在给它开放观察权限。
    let replacement = active.join("electron");
    fs::create_dir_all(&replacement)?;
    let sentinel = b"{\"replacement\":true}";
    write_fixture(replacement.join("Preferences"), sentinel)?;
    let session = Session::start(&h, STATIC)?;
    assert_eq!(session.hello["mode"], "normal");
    assert_eq!(session.hello["profile"], json!(h.profile()));
    assert_eq!(session.hello["observeBrowser"], false);
    assert_eq!(session.hello["databaseReady"], false);
    assert_eq!(read_fixture(replacement.join("Preferences"))?, sentinel);
    // 浏览器仍用固定档案；无授权的替代盘不应收到任何写入。
    assert_eq!(fs::read_dir(&active)?.count(), 1);
    assert_eq!(read_fixture(parked.join("electron/Preferences"))?, b"{\"original\":true}");
    assert_eq!(read_fixture(h.profile().join("Preferences"))?, b"{\"original\":true}");
    session.finish(None)
}

#[test]
fn legacy_profile_migrates_after_release_and_stays_put_across_a_layout_move() -> Result {
    let home = Home::new()?;
    home.bind_roots()?;
    let legacy = home.root().join("electron");
    fs::create_dir_all(legacy.join("Local Storage"))?;
    write_fixture(legacy.join("Preferences"), b"{\"legacy\":true}")?;
    write_fixture(legacy.join("Local Storage/000001.log"), b"browser records")?;
    // SingletonLock 代表旧 Chromium 进程，不属于需要迁入的浏览器数据。
    std::os::unix::fs::symlink("previous-host-1234", legacy.join("SingletonLock"))?;

    // 旧版本尚未关窗时不复制它的存储；失败不改变源档案或占用新位置。
    let lock = fs::File::open(&legacy)?;
    lock.try_lock()?;
    let blocked = home.json(&["metadata-session"])?;
    assert_eq!(blocked["profileIssue"], "dataRecovery.reason.profileInUse");
    assert!(!home.profile().try_exists()?);
    drop(lock);

    let ready = home.json(&["metadata-session"])?;
    let profile = home.profile();
    assert_eq!(ready["profile"], json!(profile));
    assert_eq!(read_fixture(profile.join("Local Storage/000001.log"))?, b"browser records");
    assert_eq!(read_fixture(legacy.join("Preferences"))?, b"{\"legacy\":true}");
    assert!(fs::symlink_metadata(profile.join("SingletonLock")).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound));

    // 在正式档案写入新值，数据盘迁移后必须读到新值而不是旧副本。
    write_fixture(profile.join("Preferences"), b"{\"updated\":true}")?;
    let target = home.0.path().join("active");
    fs::create_dir(&target)?;
    home.json(&["ui-storage", "set", "data", target.to_str().context("夹具路径不是 UTF-8")?])?;
    assert_eq!(home.json(&["storage-bootstrap"])?["active"]["data"], json!(target));
    assert!(!target.join("electron").try_exists()?);
    assert_eq!(home.json(&["metadata-session"])?["profile"], json!(profile));
    assert_eq!(read_fixture(profile.join("Preferences"))?, b"{\"updated\":true}");
    Ok(())
}

#[test]
fn migration_does_not_overwrite_an_unrecognized_destination() -> Result {
    let home = Home::new()?;
    home.bind_roots()?;
    let legacy = home.root().join("electron");
    fs::create_dir_all(&legacy)?;
    write_fixture(legacy.join("Preferences"), b"{\"legacy\":true}")?;
    // 同名目标也具有 Chromium 文件形状；不能凭此认领它或覆盖它。
    let profile = home.profile();
    fs::create_dir_all(&profile)?;
    write_fixture(profile.join("Preferences"), b"{\"unrelated\":true}")?;
    assert_eq!(home.json(&["metadata-session"])?["mode"], "recovery");
    assert_eq!(read_fixture(profile.join("Preferences"))?, b"{\"unrelated\":true}");
    assert_eq!(read_fixture(legacy.join("Preferences"))?, b"{\"legacy\":true}");

    move_fixture(&profile, home.0.path().join("unrelated"))?;
    assert_eq!(home.json(&["metadata-session"])?["profile"], json!(profile));
    assert_eq!(read_fixture(profile.join("Preferences"))?, b"{\"legacy\":true}");
    Ok(())
}
