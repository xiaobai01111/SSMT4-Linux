//! 使用真实助手和临时 HOME；测试里的目录替换、断点和损坏均不涉及真实的浏览器数据。
//! 通过 CLI 和目录项的实际状态区别“可以预览”“已排队”“已发布”；不能仅凭接口成功推断落盘。
#[path = "profile_partial.rs"]
mod profile_partial;

use super::super::move_fixture;
// 夹具的读写保留原始路径错误，避免把临时卷不可写误判成恢复器拒绝了请求。
use super::{Home, KIND, Result, STATIC, Session, browser_home, key, read_fixture, records, write_fixture};
use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::Path,
};

const ACTION: &[&str] = &["ui-metadata", "rebuild-browser-profile"];
const APPLY: &[&str] = &["ui-metadata", "apply"];
const CANCEL: &[&str] = &["ui-metadata", "cancel"];
const STATUS: &[&str] = &["ui-metadata", "status"];

fn missing() -> Result<Home> {
    missing_with(&records("私有书签"))
}

fn missing_with(contents: &Value) -> Result<Home> {
    let home = seeded(contents)?;
    // 留住原 inode，避免测试文件系统重新分配同一身份给无关目录。
    move_fixture(home.root().join("electron"), home.0.path().join("original"))?;
    Ok(home)
}

fn seeded(contents: &Value) -> Result<Home> {
    // 可信头必须由宿主实际握手建成，不能直接在 SQLite 夹具中写认证结果。
    let home = browser_home()?;
    let session = Session::normal(&home, STATIC)?;
    assert_eq!(session.observe("start", contents)?["mode"], "normal");
    session.finish(Some(contents))?;
    Ok(home)
}

// 不接受悬空链接或权限错误充作“未创建”；这里断言缺的是目录项本身。
fn no_profile(home: &Home) {
    let path = home.root().join("electron");
    assert!(path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound), "档案不应存在：{path:?}");
}

fn confirmation(report: &Value) -> Value {
    // 使用预览原样返回的 opaque ID，排除带阻断原因的行。
    let items = options(report).iter().filter_map(|item| item["id"].as_str()).collect::<Vec<_>>();
    json!({"reportId": report["reportId"], "items": items})
}

fn options(report: &Value) -> &[Value] {
    report["browserProfileRebuild"]["items"].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn queue(home: &Home) -> Result {
    queue_report(home, &home.check()?)
}

fn queue_report(home: &Home, report: &Value) -> Result {
    // 确认只传报告编号和宿主返回的项目 ID，不带档案位置或数据。
    assert_bookmark_preview(report)?;
    let queued = home.ok(ACTION, Some(&confirmation(report)))?;
    let reply: Value = serde_json::from_slice(&queued.stdout)?;
    // 待办已落盘不代表目录已发布；此时不能已经给出完成回执。
    assert_eq!((reply["pending"].as_bool(), reply["browserProfileRebuiltAt"].as_u64()), (Some(true), None));
    assert!(reply["browserProfileRebuildReceipt"].is_null());
    Ok(())
}

fn queue_during_recovery(home: &Home) -> Result<Session<'_>> {
    let session = Session::start(home, STATIC)?;
    assert_eq!(session.hello["mode"], "recovery");
    // 确认启动时的报告仍有效，不能先用共享复查替换原报告身份。
    queue_report(home, &home.json(STATUS)?)?;
    Ok(session)
}

fn isolated_from<'a>(home: &'a Home, original: &Path) -> Result<Session<'a>> {
    let session = Session::start(home, STATIC)?;
    assert_eq!(session.hello["mode"], "recovery");
    // 模式正确仍不足以隔离原档案，必须验证交给 Chromium 的实际路径。
    assert_ne!(session.hello["profile"], json!(original));
    Ok(session)
}

fn assert_bookmark_preview(report: &Value) -> Result {
    let [item] = options(report) else { return Err(format!("书签预览项缺失：{report}").into()) };
    assert_eq!((&item["origin"], &item["kind"]), (&json!(STATIC), &json!(KIND)));
    assert_eq!(item["id"].as_str().map(str::len), Some(64));
    assert!(report["browserProfileRebuild"]["blocker"].is_null(), "{report}");
    // 报告展示的是种类而不是内容，原始书签名称和用户 URL 不应跨过此接口。
    assert!(!report.to_string().contains("私有书签"));
    Ok(())
}

fn assert_published(home: &Home) -> Result {
    // 只有发布和完整回读都完成，才可清掉待办并留下完成时间。
    let restored = home.json(APPLY)?;
    assert_eq!((restored["mode"].as_str(), restored["pending"].as_bool()), (Some("normal"), Some(false)), "{restored}");
    assert!(restored["browserProfileRebuiltAt"].as_u64().is_some());
    assert!(restored["browserProfileRebuildReceipt"].as_array().is_some_and(|items| !items.is_empty()));
    Ok(())
}

fn assert_not_eligible(home: &Home, earlier: &Value) -> Result {
    // 路径变化后既要收回新报告里的按钮，也要拒绝用户先前打开的确认对话框。
    let report = home.check()?;
    let preview = &report["browserProfileRebuild"];
    assert!(preview.is_null() || preview["blocker"].is_string(), "{report}");
    assert!(!home.run(ACTION, Some(earlier))?.status.success());
    Ok(())
}

#[test]
fn replaced_profile_file_directory_and_links_never_authorize_a_rebuild() -> Result {
    let home = missing()?;
    let removed = confirmation(&home.check()?);
    let original = home.0.path().join("original");
    let path = home.root().join("electron");
    // 指向原件的链接与悬空链接都是已被占用的目录项。
    for target in [&original, &home.0.path().join("not-found")] {
        symlink(target, &path)?;
        assert_not_eligible(&home, &removed)?;
        assert_eq!(fs::read_link(&path)?, *target);
        fs::remove_file(&path)?;
    }
    write_fixture(&path, b"unrelated file")?;
    assert_not_eligible(&home, &removed)?;
    assert_eq!(read_fixture(&path)?, b"unrelated file");
    fs::remove_file(&path)?;
    // 缺失和后来出现的空目录是两个现场；必须重新检查并确认。
    queue(&home)?;
    fs::create_dir(&path)?;
    let replacement = home.check()?;
    assert_eq!(options(&replacement).len(), 1, "{replacement}");
    assert!(replacement["browserProfileRebuild"]["blocker"].is_null());
    assert_ne!(replacement["reportId"], removed["reportId"]);
    assert!(!home.run(ACTION, Some(&removed))?.status.success());
    home.reject(APPLY)?;
    assert_eq!(fs::read_dir(path)?.count(), 0);
    assert_eq!(home.json(CANCEL)?["pending"], false);
    Ok(())
}

#[test]
fn unverified_backup_never_creates_a_profile_or_issues_a_receipt() -> Result {
    let home = missing()?;
    queue(&home)?;
    // 先确认再损坏对象，避免只验证能否拒绝旧报告，而没有覆盖离线发布前的复查。
    let digest = home.current_digest(KIND, &key(STATIC))?.context("书签夹具缺少已登记的对象")?;
    // 损坏最新对象而非整个索引，验证读错误不会变成已认可的空值。
    let archive = home.metadata().join("objects").join(digest);
    write_fixture(&archive, b"damaged backup")?;
    home.reject(APPLY)?;
    no_profile(&home);
    assert_eq!(read_fixture(&archive)?, b"damaged backup");
    assert!(home.json(STATUS)?["browserProfileRebuiltAt"].is_null());
    Ok(())
}

#[test]
fn missing_isolation_keeps_the_recovery_point_and_plan() -> Result {
    let home = missing()?;
    let digest = home.current_digest(KIND, &key(STATIC))?;
    queue(&home)?;
    let unavailable = home.command().env("PATH", home.0.path()).args(APPLY).output()?;
    assert!(!unavailable.status.success());
    let status = home.json(STATUS)?;
    assert_eq!(status["pending"], true);
    assert!(status["browserProfileRebuiltAt"].is_null());
    no_profile(&home);
    assert!(digest.is_some());
    assert_eq!(home.current_digest(KIND, &key(STATIC))?, digest);
    Ok(())
}

#[test]
fn replaced_initialized_profile_requires_empty_owned_records() -> Result {
    let home = missing()?;
    let profile = home.root().join("electron");
    assert_occupied_profile_is_blocked(&home, &profile)?;

    // 浏览器已初始化过目录，但应用拥有的记录确实为空。
    fs::remove_file(profile.join("IndexedDB/record.json"))?;
    queue_during_recovery(&home)?.finish(None)?;
    // 初始化标记必须保留，直到独占发布真正替换活动目录。
    assert_eq!(read_fixture(profile.join("Local State"))?, b"{}");
    assert_published(&home)
}

fn assert_occupied_profile_is_blocked(home: &Home, profile: &Path) -> Result {
    let record = profile.join("IndexedDB/record.json");
    fs::create_dir_all(profile.join("IndexedDB"))?;
    write_fixture(profile.join("Local State"), b"{}")?;
    configure_worker(home, &records("私有书签"))?;
    // 同源同名且可读不等于可替换；有业务记录时主机不能同意恢复。
    write_fixture(&record, records("另一个档案").to_string())?;
    let occupied = home.check()?;
    assert!(occupied["browserProfileRebuild"]["blocker"].is_string());
    assert!(!home.run(ACTION, Some(&confirmation(&occupied)))?.status.success());
    Ok(())
}

#[test]
fn persisted_profile_reset_is_verified_without_writing_original_and_only_current_confirmation_applies() -> Result {
    let trusted = records("私有书签");
    let home = seeded(&trusted)?;
    let profile = home.root().join("electron");
    let record = profile.join("IndexedDB/record.json");
    let marker = profile.join("unrelated");
    let original = fs::metadata(&profile)?.ino();
    let empty = json!({"records":{},"unreadable":[],"credentials":[]});
    configure_worker(&home, &trusted)?;
    write_fixture(&marker, b"keep")?;
    write_fixture(&record, empty.to_string())?;
    // 在线只报告原档案需要复核，不可把空读数发布成新的可信状态。
    let current = Session::normal(&home, STATIC)?;
    let observed = current.observe("start", &empty)?;
    assert_eq!(observed["profileNeedsRecovery"], true);
    assert!(options(&observed).iter().any(|item| item["kind"] == KIND));
    current.finish(None)?;
    // 首个报告的严格空读数在临时窗口持共享租约时也必须可确认。
    queue_during_recovery(&home)?.finish(None)?;
    assert_eq!(fs::metadata(&profile)?.ino(), original);
    assert_eq!(read_fixture(&record)?, empty.to_string().into_bytes());
    // 已排队的确认不能跨过后来写入的正常记录。
    write_fixture(&record, records("并发新书签").to_string())?;
    home.reject(APPLY)?;
    assert_eq!(fs::metadata(&profile)?.ino(), original);
    assert_eq!(read_fixture(&marker)?, b"keep");
    home.json(CANCEL)?;
    write_fixture(&record, empty.to_string())?;
    queue(&home)?;
    assert_published(&home)?;
    assert_ne!(fs::metadata(&profile)?.ino(), original);
    assert!(!marker.exists());
    // 只恢复所选值；整个旧目录的 inode 和无关文件都留在归档名下。
    let archive = fs::read_dir(home.root())?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|entry| entry.path())
        .find(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(".browser-profile-original-")))
        .context("缺少原 Chromium 档案")?;
    assert_eq!(fs::metadata(&archive)?.ino(), original);
    assert_eq!(read_fixture(archive.join("unrelated"))?, b"keep");
    assert_eq!(read_fixture(archive.join("IndexedDB/record.json"))?, empty.to_string().into_bytes());
    Ok(())
}

// 用进程在真实暂存目录里落盘，允许精确中断“改名完成但新绑定尚未提交”的窗口。
const INTERRUPTION: &str = r#"#!/bin/sh
set -eu
request=$(cat)
file="$SSMT4_BROWSER_MAINTENANCE_PROFILE/IndexedDB/record.json"
case "$request" in
  *'"change":null'*|*'"verifyOnly":true'*) ;;
  *) mkdir -p "$(dirname "$file")"; cp "$HOME/approved.json" "$file" ;;
esac
if [ -e "$HOME/fail-after" ] && [ -e "$HOME/.SSMT4-Linux/electron/IndexedDB/record.json" ]; then exit 1; fi
if [ -e "$file" ]; then cat "$file"; else printf '{"records":{},"unreadable":[],"credentials":[]}'; fi
"#;

fn configure_worker(home: &Home, approved: &Value) -> Result {
    let dir = home.0.path();
    let runtime = dir.join("bundle/runtime");
    // 先关闭暂存文件再发布脚本，运行中的夹具永远不会打开可写的可执行 inode。
    let staged = tempfile::NamedTempFile::new_in(&runtime)?.into_temp_path();
    write_fixture(&staged, INTERRUPTION)?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o700))?;
    staged.persist(runtime.join("electron-wrapper"))?;
    write_fixture(dir.join("approved.json"), approved.to_string())?;
    Ok(())
}

fn interrupt(home: &Home, path: &Path) -> Result {
    let dir = home.0.path();
    // 故障开关只在落盘改名后生效，仍允许暂存回读先完成。
    configure_worker(home, &records("私有书签"))?;
    write_fixture(dir.join("fail-after"), b"fail readback")?;
    queue(home)?;
    home.reject(APPLY)?;
    // 已经改名后禁止取消，否则磁盘会留下无对应绑定的新档案。
    assert!(path.join("IndexedDB/record.json").is_file(), "断点应位于不可覆盖的发布之后");
    home.reject(CANCEL)?;
    let report = home.json(STATUS)?;
    assert!(report["browserProfileRebuiltAt"].is_null() && report["pending"] == true);
    fs::remove_file(dir.join("fail-after"))?;
    Ok(())
}

#[test]
fn interrupted_publication_resumes_only_with_its_own_verified_inode() -> Result {
    let home = missing()?;
    let dir = home.0.path();
    let parked = dir.join("staged");
    let path = home.root().join("electron");
    interrupt(&home, &path)?;
    move_fixture(&path, &parked)?;
    // 两代目录同时存在于同一文件系统，排除短期 inode 重用造成的假通过。
    // 同名碰撞后的每一轮都要核对原凭据，不能按目录名继续上次发布。
    fs::create_dir(&path)?;
    write_fixture(path.join("unrelated"), b"keep")?;
    home.reject(APPLY)?;
    assert_eq!(read_fixture(path.join("unrelated"))?, b"keep");
    move_fixture(&path, dir.join("unrelated-profile"))?;
    move_fixture(&parked, &path)?;
    // 放回刚才发布的那一代后，用同一确认继续；回执与新绑定一起出现。
    assert_published(&home)?;
    let session = Session::normal(&home, STATIC)?;
    session.verify_start(&records("私有书签"))?;
    session.finish(None)
}

#[test]
fn failed_worker_readback_can_be_cancelled_before_publication() -> Result {
    let home = missing()?;
    let unreadable = json!({"records":{},"unreadable":["bookmarks"],"credentials":[]});
    write_fixture(home.0.path().join("browser-static.json"), unreadable.to_string())?;
    queue(&home)?;
    home.reject(APPLY)?;
    // 不能把只读失败等价为空；暂存失败时仍可取消，原位置必须保持缺失。
    no_profile(&home);
    let cancelled = home.json(CANCEL)?;
    assert!(cancelled["pending"] == false && cancelled["browserProfileRebuiltAt"].is_null());
    Ok(())
}

#[test]
fn a_previously_bound_empty_profile_cannot_confirm_an_empty_selection() -> Result {
    let empty = json!({"records":{},"unreadable":[],"credentials":[]});
    // 这次真实的空观测绑定原目录，但并未产生任何浏览器可信头。
    let home = missing_with(&empty)?;
    let report = home.check()?;
    assert_eq!(report["mode"], "recovery");
    assert!(options(&report).is_empty());
    assert!(report["browserProfileRebuild"]["blocker"].is_string());
    assert!(!home.run(ACTION, Some(&confirmation(&report)))?.status.success());
    no_profile(&home);
    Ok(())
}

#[test]
fn a_second_window_cannot_open_a_reappeared_profile_while_rebuilding() -> Result {
    let home = missing()?;
    // 即使原目录回来，尚未核销的专用待办仍高于当前目录存在性的判断。
    let owner = queue_during_recovery(&home)?;
    let path = home.root().join("electron");
    move_fixture(home.0.path().join("original"), &path)?;
    // 第一窗口仍持有布局租约；第二窗口不执行恢复，也不能趁原目录回来就切回普通模式。
    isolated_from(&home, &path)?.finish(None)?;
    home.json(CANCEL)?;
    owner.finish(None)
}

#[test]
fn protected_compensation_reopens_in_recovery_without_publishing_or_blocking_preferences() -> Result {
    let trusted = records("私有书签");
    let home = seeded(&trusted)?;
    let root = home.root();
    let active = root.join("electron");
    let empty = json!({"records":{},"unreadable":[],"credentials":[]});
    write_fixture(active.join("unrelated"), b"original")?;
    configure_worker(&home, &trusted)?;
    let current = Session::normal(&home, STATIC)?;
    assert_eq!(current.observe("start", &empty)?["profileNeedsRecovery"], true);
    current.finish(None)?;
    let isolated = Session::start(&home, STATIC)?;
    queue_report(&home, &home.json(STATUS)?)?;
    isolated.finish(None)?;
    let fail_readback = home.0.path().join("fail-after");
    write_fixture(&fail_readback, b"fail readback")?;
    home.reject(APPLY)?;
    fs::remove_file(fail_readback)?;

    // 用已经验证的目录和日志预设受保护的重开现场，不在运行过程中换文件。
    let db = Connection::open_with_flags(home.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let saved: String = db.query_row("SELECT value FROM state WHERE name='browserProfileStage'", [], |row| row.get(0))?;
    let journal: Value = serde_json::from_str(&saved)?;
    let id = journal["id"].as_str().context("发布日志缺少 ID")?;
    let archived = root.join(format!(".browser-profile-original-{id}"));
    let staged = root.join(format!(".browser-profile-{id}"));
    move_fixture(&active, &staged)?;
    let (key, binding): (String, String) =
        db.query_row("SELECT name,value FROM state WHERE name GLOB 'browser-profile-volume:*'", [], |row| row.try_into())?;
    let compensation = serde_json::to_string(&key)?;
    let registered = db.execute("INSERT INTO state VALUES('browserProfileCompensation',?)", [compensation]);
    registered.context("登记阻止档案放行的补偿夹具")?;
    drop(db);

    let reopened = isolated_from(&home, &active)?;
    let report = home.json(STATUS)?;
    assert_eq!(
        report["planProgress"],
        json!({"scope":"browser","phase":"publishing","items":[],"blocker":"dataRecovery.reason.browserProfileCompensation"}),
    );
    assert!(report["browserProfileRebuiltAt"].is_null());
    reopened.finish(None)?;
    home.reject(CANCEL)?;
    home.reject(APPLY)?;
    assert_eq!(home.json(&["ui-preferences", "theme", "dark"])?["theme"], "dark");
    assert_eq!(home.index()?.query_row("SELECT value FROM state WHERE name=?", [&key], |row| row.get::<_, String>(0))?, binding);
    assert_eq!(read_fixture(archived.join("unrelated"))?, b"original");
    assert_eq!(read_fixture(staged.join("IndexedDB/record.json"))?, trusted.to_string().into_bytes());
    no_profile(&home);
    Ok(())
}
