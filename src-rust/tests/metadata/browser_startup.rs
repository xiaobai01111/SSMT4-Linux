//! 真实会话握手和离线请求共用临时档案；用离线进程的请求记录判断路径，不靠计时。
#[path = "browser_history.rs"]
mod browser_history;
#[path = "profile_rebuild.rs"]
mod profile_rebuild;
use super::{Home, Result, home_games, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
};

const STATIC: &str = "file://";
const LOOPBACK: &str = "http://127.0.0.1:4173";
const KIND: &str = "browser-bookmarks";

// 维护进程按来源返回完整现场，验证指令只回读，实际写入指令才替换夹具。
// 即使读数不可用也先记下请求；用例不等待真实超时就能发现错误派生。
const WORKER: &str = r#"#!/bin/sh
set -eu
request=$(cat)
printf '%s\n' "$request" >> "$HOME/browser-requests"
case "$request" in
  *'"page":"file://'*) state="$HOME/browser-static.json" ;;
  *'"page":"http://127.0.0.1:'*) state="$HOME/browser-loopback.json" ;;
  *) exit 1 ;;
esac
case "$request" in
  *'"change":null'*|*'"verifyOnly":true'*) ;;
  *) cp "$HOME/browser-restored.json" "$state" ;;
esac
exec cat "$state"
"#;

fn browser_home() -> Result<Home> {
    let mut home = Home::new()?;
    let bundle = home.0.path().join("bundle");
    for dir in ["bin", "runtime", "electron/desktop"] {
        fs::create_dir_all(bundle.join(dir))?;
    }
    // 从临时安装布局解析真正的助手入口；不用工作树静态生成物或系统 Electron。
    let binary = bundle.join("bin/ssmt4-linux");
    // 跨卷时由独立进程复制；其他并行测试派生的进程不会短暂继承此可写 FD。
    if fs::hard_link(&home.1, &binary).is_err() {
        let copied = Command::new("cp").arg("--").arg(&home.1).arg(&binary).status()?;
        if !copied.success() {
            return Err(format!("复制桌面测试助手失败：{copied}").into());
        }
    }
    home.1 = binary;
    // 保留维护入口哨兵，只有 Chromium 档案的读写由小型进程夹具提供。
    let script = "electron/desktop/browser-maintenance.mjs";
    fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(script), bundle.join(script))?;
    let worker = bundle.join("runtime/electron-wrapper");
    write_fixture(&worker, WORKER)?;
    fs::set_permissions(worker, fs::Permissions::from_mode(0o700))?;
    Ok(home)
}

struct Session<'a> {
    home: &'a Home,
    origin: &'static str,
    child: Child,
    hello: Value,
}

impl<'a> Session<'a> {
    fn start(home: &'a Home, origin: &'static str) -> Result<Self> {
        let child = home
            .command()
            .env("TMPDIR", home.0.path())
            .arg("metadata-session")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("启动浏览器会话助手")?;
        let mut session = Self { home, origin, child, hello: Value::Null };
        let stdout = session.child.stdout.take().context("会话助手缺少标准输出")?;
        let mut line = String::new();
        // 等真实首行再读取来源；进程继续持有布局租约，不提前模拟会话结束。
        BufReader::new(stdout).read_line(&mut line)?;
        session.hello = serde_json::from_str(&line).context("会话助手未返回握手")?;
        Ok(session)
    }

    fn normal(home: &'a Home, origin: &'static str) -> Result<Self> {
        let session = Self::start(home, origin)?;
        assert_eq!(session.hello["mode"], "normal", "{}", session.hello);
        // 不能把临时恢复档案误认成允许上传可信读数的活动档案。
        assert_eq!(session.hello["profile"], json!(home.root().join("electron")));
        // 真实 Chromium 首次打开时会建立存储目录；通常启动测试保留这个现场。
        fs::create_dir_all(home.root().join("electron/IndexedDB"))?;
        Ok(session)
    }

    // 使用首行发回的轮次 ID，走与桌面桥相同的参数和校验入口。
    fn observe(&self, phase: &str, records: &Value) -> Result<Value> {
        let id = self.hello["sessionId"].as_str().context("会话助手缺少本轮 ID")?;
        let output = self.home.ok(&["ui-metadata", "browser-observe", id, self.origin, phase], Some(records))?;
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn verify_start(&self, records: &Value) -> Result {
        assert_eq!(bookmark(&self.observe("start", records)?, self.origin)["state"], "consistent");
        Ok(())
    }

    fn finish(mut self, sealed: Option<&Value>) -> Result {
        if let Some(records) = sealed {
            self.observe("close", records)?;
            self.child.stdin.as_mut().context("会话助手缺少标准输入")?.write_all(b"closed\n")?;
        }
        // 没有页面封存回执时用 EOF，和实际重启失败握手的窗口一样。
        drop(self.child.stdin.take());
        assert!(self.child.wait()?.success());
        Ok(())
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // 断言失败也要释放租约和临时档案。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// 只改同一条书签的名称，保持 ID 和 URL 的身份不变。
fn records(name: &str) -> Value {
    let value = json!({"formatVersion":1,"links":[{"id":1,"name":name,"url":"https://example.invalid/"}]});
    json!({"records":{"bookmarks":value},"unreadable":[],"credentials":[]})
}

// 报告用来源摘要而非 URL 关联可信书签；同一角色可以在两种来源各有一份。
fn key(origin: &str) -> String {
    digest(origin.as_bytes())
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn bookmark<'a>(report: &'a Value, origin: &str) -> &'a Value {
    let key = key(origin);
    report["items"]
        .as_array()
        .expect("助手报告应包含条目")
        .iter()
        .find(|row| row["kind"] == KIND && row["key"] == key && row["source"] == "trusted")
        .unwrap_or_else(|| panic!("报告缺少 {origin} 的可信书签: {report}"))
}

fn assert_pending(report: &Value, origin: &str) {
    let pending = bookmark(report, origin);
    assert_eq!(pending["state"], "runtime-pending", "{origin}");
    assert_eq!(pending["actions"], json!([]), "{origin}");
}

// 通过真正的第一次启动建立可信头，随后封存的读数不具有接受变更的权限。
fn seed_origin(home: &Home, origin: &'static str, (first, last): (&Value, &Value)) -> Result {
    let session = Session::normal(home, origin)?;
    session.verify_start(first)?;
    session.finish(Some(last))
}

// 检查进程收到的请求顺序，不接受仅返回「成功」的伪回读。
fn requests(home: &Home) -> Result<Vec<Value>> {
    let trace = fs::read_to_string(home.0.path().join("browser-requests"))?;
    Ok(trace.lines().map(serde_json::from_str).collect::<serde_json::Result<_>>()?)
}

#[test]
fn sealed_browser_read_does_not_clean_shutdown_after_profile_replacement() -> Result {
    let home = browser_home()?;
    let mut session = Session::start(&home, LOOPBACK)?;
    assert_eq!(session.hello["mode"], "normal", "{}", session.hello);
    let profile = home.root().join("electron");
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
    let mut stdin = session.child.stdin.take().context("会话助手缺少标准输入")?;
    stdin.write_all(b"closed\n")?;
    drop(stdin);
    assert!(!session.child.wait()?.success());
    let index = home.index()?;
    let bool_state = |key: &str| index.query_row("SELECT value FROM state WHERE name=?", [key], |r| r.get::<_, String>(0));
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
    assert_ne!(restricted.hello["profile"], json!(home.root().join("electron")));
    assert_eq!(static_head()?, Some(trusted));
    restricted.finish(None)
}

fn confirm_restore(home: &Home, original: &Value, changed: &Value) -> Result<Vec<u8>> {
    let session = Session::normal(home, LOOPBACK)?;
    session.verify_start(original)?;
    home.json(&["ui-preferences", "home-games", "select", "first"])?;
    let before = fs::read_to_string(home.conf())?;
    let native_change = before.replace("=first", "=second");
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

fn assert_restored_requests(calls: &[Value], original: &Value, changed: &Value) -> Result {
    // 完整独占扫描也读取未选择的历史静态来源，而不是把旧在线回执拿来当现场。
    let static_scan = calls.iter().any(|request| {
        let page = request["page"].as_str();
        page.is_some_and(|page| page.starts_with(STATIC)) && request["change"].is_null()
    });
    assert!(static_scan, "{calls:?}");
    let mut loopback = calls.iter().filter(|request| request["page"] == LOOPBACK);
    assert_eq!(loopback.next().context("缺少独占离线读数")?["change"], Value::Null);
    let expected = json!({"role":"bookmarks","before":changed["records"]["bookmarks"],"after":original["records"]["bookmarks"]});
    // 预检和回写必须使用同样的前态和目标；只有预检带只读标志。
    let mut verify = expected.clone();
    verify["verifyOnly"] = json!(true);
    assert_eq!(loopback.next().context("缺少写入前复核")?["change"], verify);
    assert_eq!(loopback.next().context("缺少已确认的回写")?["change"], expected);
    Ok(())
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
    assert_eq!(rejected.hello["profile"], json!(home.root().join("electron")));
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
    assert_restored_requests(&requests(&home)?, &original, &changed)?;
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
    let profile = h.root().join("electron");
    assert_eq!(first["profile"], json!(profile));
    write_fixture(profile.join("Preferences"), b"{}")?;
    // 不碰真实 Electron 会话：该标记只代表独立 HOME 中已经存在的 Chromium 档案。
    move_fixture(h.metadata(), h.0.path().join("archived-metadata"))?;
    let healthy = h.json(&["metadata-session"])?;
    assert_eq!(healthy["profile"], first["profile"]);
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
fn replaced_data_root_never_authorizes_chromium_when_recovery_repository_is_unavailable() -> Result {
    let h = browser_home()?;
    h.json(&["metadata-session"])?;
    let active = h.0.path().join("active");
    fs::create_dir(&active)?;
    h.json(&["ui-storage", "set", "data", active.to_str().context("夹具路径不是 UTF-8")?])?;
    let layout = h.json(&["storage-bootstrap"])?;
    assert_eq!(layout["active"]["data"], json!(active));
    write_fixture(active.join("electron/Preferences"), b"{\"original\":true}")?;
    move_fixture(h.metadata(), h.0.path().join("archived-metadata"))?;
    let healthy = h.json(&["metadata-session"])?;
    assert_eq!(healthy["profile"], json!(active.join("electron")));
    let parked = h.0.path().join("parked");
    move_fixture(&active, &parked)?;
    let replacement = active.join("electron");
    fs::create_dir_all(&replacement)?;
    let sentinel = b"{\"replacement\":true}";
    write_fixture(replacement.join("Preferences"), sentinel)?;
    let session = Session::start(&h, STATIC)?;
    assert_eq!(session.hello["mode"], "recovery");
    assert_ne!(session.hello["profile"], json!(replacement));
    assert_eq!(session.hello["observeBrowser"], false);
    assert_eq!(session.hello["databaseReady"], false);
    assert_eq!(read_fixture(replacement.join("Preferences"))?, sentinel);
    assert_eq!(fs::read_dir(&active)?.count(), 1);
    assert_eq!(read_fixture(parked.join("electron/Preferences"))?, b"{\"original\":true}");
    session.finish(None)
}
