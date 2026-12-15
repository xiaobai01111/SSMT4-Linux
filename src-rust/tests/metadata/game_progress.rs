//! 在生产宿主与独立读连接之间对照实时状态、恢复凭据和结算历史。
//! 回环服务只卡住第二块，首块必须由下载器自行确认和复用。
#[path = "../../server/download/http_fixture.rs"]
mod http_fixture;

use super::{Home, Host, Result, db, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use http_fixture::Fixture;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

const GAME: &str = "fixture-game";
const FIRST: &str = "bytes=0-1048575";
const SECOND: &str = "bytes=1048576-2097151";
const PROGRESS: &str = "game-progress.json";

fn seed(home: &Home) -> Result<Fixture> {
    // Python 只生成临时资源和提供 HTTP 服务，执行与结果由真实 Rust 宿主给出。
    let http = Fixture::new("{}")?;
    let status = Command::new("python3")
        .args(["-B", concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures"), "game.seed"])
        .arg(&home.1)
        .arg(home.0.path())
        .arg(http.path(""))
        .status()?;
    assert!(status.success());
    // 一次只调度一个文件，给它两个连接。默认并发下最后一个成员可能只分到单流。
    home.ok(&["ui-download-config", "set", "1", "2", "2", "0", "12"], None)?;
    // 沿用交付单中的长度、摘要和 URL，只改变本次服务器交付第二块的速度。
    let scenario = http.path("scenario.json");
    let mut rules: Value = serde_json::from_slice(&read_fixture(&scenario)?)?;
    rules["/asset4"] = json!([
        {"archive":"asset4.bin","match":{"Range":SECOND},"gate_body":[0,"body"],"paced_gate":true,"repeat":true},
        {"archive":"asset4.bin","repeat":true}
    ]);
    write_fixture(scenario, serde_json::to_vec(&rules)?)?;
    Ok(http)
}

fn wait(host: &Host, request: &Value, ready: impl Fn(&Value) -> bool) -> Result<Value> {
    // 等待实际的宿主回执，超时要报告最后一帧，避免按固定延迟猜测工人状态。
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let row = host.call(request)?;
        if ready(&row) {
            return Ok(row);
        }
        assert!(Instant::now() < deadline, "等待 {request} 超时，最后的宿主回执 {row}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn counts(conn: &Connection, id: &str) -> Result<(i64, i64, i64)> {
    // 只计算原父号下已经提交的结果，避免其他组件的阶段影响断言。
    let sql = "SELECT (SELECT count(*) FROM task_stages WHERE job_id=?1),
        (SELECT count(*) FROM install_history WHERE job_id=?1),
        (SELECT count(*) FROM game_installations WHERE job_id=?1)";
    Ok(conn.query_row(sql, [id], |row| row.try_into())?)
}

fn requests(http: &Fixture) -> Result<Vec<Value>> {
    // 暂停回执只等下载写者排空。服务端可能稍后才追加旧连接的 end 事件。
    // 比较完整的请求记录，保留请求号和 Range，既能发现重发，也不会误报迟到的关闭。
    let log = fs::read_to_string(http.path("requests.jsonl"))?;
    let mut rows = Vec::new();
    for line in log.lines() {
        let event: Value = serde_json::from_str(line)?;
        if event["event"] == "request" {
            rows.push(event);
        }
    }
    Ok(rows)
}

fn start_download(home: &Home, http: &mut Fixture, host: &Host) -> Result<String> {
    let row = host.call(&json!({"op":"enqueueGame","gameId":GAME,"channel":"cn","quality":"tree"}))?;
    let id = row["jobId"].as_str().context("未收到父任务号")?;
    let get = json!({"op":"get","jobId":id});
    http.read_when_available("body.reached").with_context(|| format!("尚未到达第二块，任务 {:?}", host.call(&get)))?;
    let path = home.root().join("cache").join(id);
    assert!(fs::read_to_string(path.join("plan.json"))?.contains(&http.url(0, "/asset4")));
    Ok(id.to_owned())
}

fn partial(home: &Home, http: &mut Fixture, host: &Host) -> Result<String> {
    let job = start_download(home, http, host)?;
    let id = job.as_str();
    let get = json!({"op":"get","jobId":id});
    let path = home.root().join("cache").join(id);
    let conn = Connection::open(db(home))?;
    // 同一阶段连父记录和更新时间都不动，避免把持续采样转移到另一张表。
    let parent = || -> rusqlite::Result<(String, i64)> {
        conn.query_row("SELECT record,updated_ns FROM download_tasks WHERE job_id=?1", [id], |row| row.try_into())
    };
    let frozen = parent()?;
    // 首块已经完成。只观察随后慢速到达的第二块，不能用第一块冒充多次采样。
    let mut previous = 1048576;
    // 等收到两个不同的持久样本，保证覆盖一秒限频。每轮再从详情和活动页读实时值。
    for _ in 0..2 {
        previous = observe(host, (&get, &path), previous)?;
        assert_eq!(counts(&conn, id)?, (0, 0, 0));
        assert_eq!(parent()?, frozen);
    }
    Ok(job)
}

fn observe(host: &Host, (get, path): (&Value, &Path), previous: u64) -> Result<u64> {
    let current = wait(host, get, |r| {
        let Some(last) = r["stageHistory"].as_array().and_then(|s| s.last()) else { return false };
        last["received"].as_u64().is_some_and(|bytes| bytes > previous)
    })?;
    let file: Value = serde_json::from_slice(&read_fixture(path.join(PROGRESS))?)?;
    let last = file["stages"].as_array().and_then(|s| s.last()).context("缺少阶段")?;
    let sampled = last["received"].as_u64().context("缺少读数")?;
    assert_eq!(last["phase"], "downloading");
    assert!(sampled > previous);
    // 慢速响应仍在推进。列表与详情按轮询顺序单调增长，不要求和一秒前的样本完全相同。
    let page = host.call(&json!({"op":"list","scope":"active"}))?;
    let received = current["received"].as_u64().context("详情缺少进度")?;
    assert!(page["items"][0]["received"].as_u64().context("列表缺少进度")? >= received);
    assert!(received < current["total"].as_u64().context("缺少总量")?);
    Ok(sampled)
}

fn protect(host: &Host, path: &Path) -> Result {
    let scan = host.call(&json!({"op":"cacheScan"}))?;
    let id = &scan["operationId"];
    wait(host, &json!({"op":"cacheStatus","operationId":id}), |row| row["phase"] == "complete")?;
    let page = host.call(&json!({"op":"cachePage","scanId":id,"source":"game_install","offset":0}))?;
    let items = page["items"].as_array().context("没有游戏缓存页")?;
    // 安装仍暂停时，全选与安全清理都不应触碰原成员和显示快照。
    for name in [PROGRESS, "transfer.json", "request.json", "plan.json"] {
        assert!(items.iter().any(|item| item["name"] == name && item["selectable"] == false), "{page}");
    }
    let preview = host.call(&json!({"op":"cachePreview","scanId":id,"source":"game_install","mode":"allUnused"}))?;
    assert_eq!(preview["items"], 0);
    let clean = host.call(&json!({"op":"cacheCleanSafe","scanId":id,"source":"game_install"}))?;
    let result = wait(host, &json!({"op":"cacheCleanStatus","operationId":clean["operationId"]}), |r| r["phase"] != "cleaning")?;
    assert_eq!(result["phase"], "complete");
    assert_eq!(result["deleted"], 0);
    // 盘点状态之外再检查磁盘实物，下面的重启还会验证块回执可继续使用。
    assert!(path.join(PROGRESS).is_file());
    let member = path.join("transfers/4");
    assert!(member.join("transfer.json").is_file() && member.join("request.json").is_file());
    let leaves = fs::read_dir(member)?.collect::<std::io::Result<Vec<_>>>()?;
    assert!(leaves.iter().any(|f| f.file_name().to_string_lossy().starts_with("block-")));
    Ok(())
}

fn check_snapshots(home: &Home, file: &Path, (get, paused): (&Value, &Value)) -> Result {
    // 同一任务、阶段和计划的过期快照夸大到 100%，仍只能显示经复核的真实断点。
    // 随后截断同一文件，确认读失败也不消耗任何传输凭据。
    let mut stale: Value = serde_json::from_slice(&read_fixture(file)?)?;
    let mut foreign = stale.clone();
    foreign["id"] = json!(1);
    // 同名文件不能改变控制阶段，终态也不能由缓存中的展示历史引入。
    let mut terminal = stale.clone();
    terminal["stages"].as_array_mut().unwrap().last_mut().unwrap()["phase"] = json!("complete");
    stale["stages"].as_array_mut().unwrap().last_mut().unwrap()["received"] = paused["total"].clone();
    for bytes in [serde_json::to_vec(&stale)?, serde_json::to_vec(&foreign)?, serde_json::to_vec(&terminal)?, b"{".to_vec()] {
        write_fixture(file, bytes)?;
        let host = Host::start(home)?;
        let item = host.call(get)?;
        assert_eq!(item["phase"], "paused");
        assert_eq!(item["stageHistory"].as_array().unwrap().last().unwrap()["phase"], "paused");
        assert_eq!(item["received"], paused["received"]);
        host.shutdown()?;
    }
    Ok(())
}

fn legacy(home: &Home, file: &Path, id: &str) -> Result<Connection> {
    // 模拟旧版只留下阶段样本。它是历史前缀，不能影响继续时的断点。
    fs::remove_file(file)?;
    let conn = Connection::open(db(home))?;
    let sql = "INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total) VALUES(?1,'paused','',1,2,1,2)";
    let inserted = conn.execute(sql, [id])?;
    assert_eq!(inserted, 1);
    Ok(conn)
}

#[test]
fn progress_survives_restart_without_sql_samples_and_settles_once() -> Result {
    let home = Home::new()?;
    let mut http = seed(&home)?;
    let host = Host::start(&home)?;
    let id = partial(&home, &mut http, &host)?;
    let path = home.root().join("cache").join(&id);
    let last = host.call(&json!({"op":"get","jobId":id}))?;
    let get = json!({"op":"get","jobId":id});
    host.call(&json!({"op":"pause","jobId":id}))?;
    let paused = wait(&host, &get, |r| r["phase"] == "paused")?;
    // 暂停先排空网络写者，所以已确认量必须小于带着慢速缓冲的活动读数。
    let confirmed = paused["received"].as_u64().context("未报告断点")?;
    assert!(confirmed >= 1048576 && confirmed < last["received"].as_u64().context("未报告传输中进度")?);
    assert_eq!(paused["stageHistory"].as_array().unwrap().last().unwrap()["received"], paused["received"]);
    protect(&host, &path)?;
    // 不走正常关机，验证暂停回执返回时所有必要的状态已经可恢复。
    drop(host);
    let file = path.join(PROGRESS);
    check_snapshots(&home, &file, (&get, &paused))?;
    let conn = legacy(&home, &file, &id)?;
    let host = Host::start(&home)?;
    // 旧版暂停读数故意与实际进度不符。列表和详情要指向同一份恢复结果。
    let restored = host.call(&get)?;
    assert_eq!(restored["received"], paused["received"]);
    // 旧库末段和当前暂停是同一次，详情只显示当前经复核的读数。
    let stages = restored["stageHistory"].as_array().context("缺少升级后的阶段")?;
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0]["received"], paused["received"]);
    let page = host.call(&json!({"op":"list","scope":"active"}))?;
    assert_eq!(page["items"][0]["received"], paused["received"]);
    host.call(&json!({"op":"resume","jobId":id}))?;
    wait(&host, &get, |r| r["phase"] == "downloading")?;
    assert_eq!(counts(&conn, &id)?, (1, 0, 0));
    write_fixture(http.path("body.release"), [])?;
    let finished = wait(&host, &get, |r| r["phase"] == "complete")?;
    assert_eq!(finished["stageHistory"][0]["received"], 1);
    assert_eq!(finished["stageHistory"][1]["phase"], "queued");
    host.shutdown()?;
    assert!(!file.exists());
    // 工作文件已经退役。重启后的详情只能依靠结算事务中的阶段和正式登记。
    let committed = counts(&conn, &id)?;
    assert!(committed.0 > 2 && (committed.1, committed.2) == (1, 1));
    let reopened = Host::start(&home)?;
    assert_eq!(reopened.call(&get)?, finished);
    assert_eq!(counts(&conn, &id)?, committed);
    reopened.shutdown()?;
    // 第一块没有再次请求，第二块必须重新传输才允许发布。
    let traffic = requests(&http)?;
    assert_eq!(traffic.iter().filter(|r| r["range"] == FIRST).count(), 1);
    assert_eq!(traffic.iter().filter(|r| r["range"] == SECOND).count(), 2);
    Ok(())
}

#[test]
fn published_receipt_finishes_interrupted_parent_without_reinstalling() -> Result {
    let home = Home::new()?;
    let http = seed(&home)?;
    write_fixture(http.path("body.release"), [])?;
    let host = Host::start(&home)?;
    let conn = Connection::open(db(&home))?;
    // 只在合成库中阻断成功后的父头确认，安装登记与历史按原事务实际提交。
    conn.execute_batch(
        "CREATE TRIGGER interrupt_parent BEFORE UPDATE OF record ON download_tasks
         WHEN NEW.kind='game' AND json_extract(NEW.record,'$.phase')='complete'
         BEGIN SELECT RAISE(ABORT,'模拟父任务确认中断'); END",
    )?;
    let row = host.call(&json!({"op":"enqueueGame","gameId":GAME,"channel":"cn","quality":"tree"}))?;
    let id = row["jobId"].as_str().context("缺少任务号")?;
    let get = json!({"op":"get","jobId":id});
    let finished = wait(&host, &get, |r| r["phase"] == "complete")?;
    drop(host);
    let parent = || -> rusqlite::Result<(String, bool)> {
        let sql = "SELECT json_extract(record,'$.phase'),json_extract(record,'$.settled') FROM download_tasks WHERE job_id=?1";
        conn.query_row(sql, [id], |row| row.try_into())
    };
    let file = home.root().join("cache").join(id).join(PROGRESS);
    let committed = counts(&conn, id)?;
    assert!(committed.0 > 1 && (committed.1, committed.2) == (1, 1));
    assert_eq!(parent()?, ("publishing".into(), false));
    assert!(file.is_file());
    let traffic = requests(&http)?;
    conn.execute_batch("DROP TRIGGER interrupt_parent")?;
    // 第一次重启只补父头并退役，第二次重启直接读历史。均不可再发出下载请求。
    for _ in 0..2 {
        let reopened = Host::start(&home)?;
        assert_eq!(reopened.call(&get)?, finished);
        assert_eq!(parent()?, ("complete".into(), true));
        assert_eq!(counts(&conn, id)?, committed);
        assert!(!file.exists());
        reopened.shutdown()?;
    }
    assert_eq!(requests(&http)?, traffic);
    Ok(())
}

// 从已确认第一块、第二块还在途的真实父任务开始，每个用例独占自己的服务和目录。
fn paused_game(home: &Home, http: &mut Fixture) -> Result<String> {
    let host = Host::start(home)?;
    let id = start_download(home, http, &host)?;
    let get = json!({"op":"get","jobId":id});
    // 第二块请求到达时，第一块可能还在写。等首代的零偏移回执落盘再发暂停。
    let path = home.root().join("cache").join(&id);
    let receipt = path.join("transfers/4/block-1-0.json");
    wait(&host, &get, |_| receipt.is_file())?;
    host.call(&json!({"op":"pause","jobId":id}))?;
    let paused = wait(&host, &get, |r| r["phase"] == "paused")?;
    assert!(paused["received"].as_u64().is_some_and(|bytes| bytes >= 1048576));
    host.shutdown()?;
    assert!(receipt.is_file() && path.join(PROGRESS).is_file());
    Ok(id)
}

#[test]
fn bad_member_index_only_degrades_its_parent_and_cannot_authorize_resume() -> Result {
    let home = Home::new()?;
    let mut http = seed(&home)?;
    let id = paused_game(&home, &mut http)?;
    let cache = home.root().join("cache");
    let members = cache.join(&id).join("transfers");
    // 已发布成员有合法传输日志，但目录序号不在此计划中。另一个暂停组件应照常可用。
    move_fixture(members.join("0"), members.join("8"))?;
    let sibling = json!({"id":66,"phase":"paused","kind":"dxvk","release_id":"dxvk.fixture","release":null,"work_name":null});
    let created = fs::create_dir(cache.join("66"));
    created.context("准备独立组件目录")?;
    write_fixture(cache.join("66/job.json"), serde_json::to_vec(&sibling)?)?;
    let traffic = requests(&http)?;
    let host = Host::start(&home)?;
    assert_eq!(host.call(&json!({"op":"list","scope":"active"}))?["items"].as_array().unwrap().len(), 2);
    assert_eq!(host.call(&json!({"op":"get","jobId":"66"}))?["kind"], "dxvk");
    // 越界目录使成员汇总整体不可用，不能用剩余成员的部分和替代暂停回执。
    let before = host.call(&json!({"op":"get","jobId":id}))?;
    assert_eq!(before["phase"], "paused");
    assert!(before["received"].as_u64().is_some_and(|bytes| bytes >= 1048576));
    // 首屏可用之后，实际派工仍须拒绝错误索引，且不会偷偷发出任何新请求。
    let err = host.call(&json!({"op":"resume","jobId":id})).expect_err("越界成员不能用于续传");
    assert!(err.to_string().contains("成员序号越界"), "{err}");
    // 继续失败不能先行写入新的排队阶段，也不能生成失败安装的历史。
    assert_eq!(host.call(&json!({"op":"get","jobId":id}))?, before);
    host.shutdown()?;
    assert_eq!(requests(&http)?, traffic);
    let conn = Connection::open(db(&home))?;
    assert_eq!(counts(&conn, &id)?, (0, 0, 0));
    Ok(())
}

#[test]
fn cancelling_after_restart_keeps_the_last_durable_stop_amount() -> Result {
    let home = Home::new()?;
    let mut http = seed(&home)?;
    let id = paused_game(&home, &mut http)?;
    let conn = Connection::open(db(&home))?;
    // 模拟父取消已提交、工人还没来得及排空。传输器启动时会把未完成成员归档为取消。
    let (bytes,): (i64,) = conn.query_row(
        "UPDATE download_tasks SET record=json_set(record,'$.phase','cancelling')
         WHERE job_id=?1 RETURNING json_extract(record,'$.received')",
        [&id],
        |row| row.try_into(),
    )?;
    let host = Host::start(&home)?;
    let item = wait(&host, &json!({"op":"get","jobId":id}), |r| r["phase"] == "cancelled")?;
    assert_eq!(item["received"], bytes);
    host.shutdown()?;
    // 再次重启验证持久终态。归档后的成员读数不能把已停下来的计数清零。
    let reopened = Host::start(&home)?;
    assert_eq!(reopened.call(&json!({"op":"get","jobId":id}))?, item);
    reopened.shutdown()?;
    let sql = "SELECT count(*),max(received) FROM task_stages WHERE job_id=?1 AND phase='cancelled'";
    let stop: (i64, i64) = conn.query_row(sql, [&id], |row| row.try_into())?;
    assert_eq!(stop, (1, bytes));
    let committed = counts(&conn, &id)?;
    assert_eq!((committed.1, committed.2), (1, 0));
    Ok(())
}

#[test]
fn foreign_snapshot_is_preserved_through_resume_and_publication() -> Result {
    let home = Home::new()?;
    let mut http = seed(&home)?;
    let id = paused_game(&home, &mut http)?;
    let file = home.root().join("cache").join(&id).join(PROGRESS);
    let mut foreign: Value = serde_json::from_slice(&read_fixture(&file)?)?;
    // 保留目录、计划和所有计量，仅换父任务号，排除解析错误的干扰。
    foreign["id"] = json!(1);
    let original = serde_json::to_vec(&foreign)?;
    write_fixture(&file, &original)?;
    let host = Host::start(&home)?;
    host.call(&json!({"op":"resume","jobId":id}))?;
    let get = json!({"op":"get","jobId":id});
    wait(&host, &get, |r| r["phase"] == "downloading")?;
    assert_eq!(read_fixture(&file)?, original);
    write_fixture(http.path("body.release"), [])?;
    let done = wait(&host, &get, |r| r["phase"] == "complete")?;
    // 无法写盘仍须把内存中的发布阶段与唯一成功终态一并归档，不能回收外来文件。
    let phases = done["stageHistory"].as_array().context("缺少结算阶段")?;
    assert_eq!(phases[phases.len() - 2]["phase"], "publishing");
    assert_eq!(phases.last().unwrap()["phase"], "complete");
    host.shutdown()?;
    assert_eq!(read_fixture(&file)?, original);
    Ok(())
}

#[test]
fn unowned_progress_directory_does_not_mask_member_inventory() -> Result {
    let home = Home::new()?;
    let mut http = seed(&home)?;
    let id = paused_game(&home, &mut http)?;
    let file = home.root().join("cache").join(&id).join(PROGRESS);
    // 目录占用了显示文件名。清单应跳过这一项，同时保护其余成员的恢复凭据。
    move_fixture(&file, home.0.path().join("saved"))?;
    let created = fs::create_dir(&file);
    created.context("准备同名异常目录")?;
    let host = Host::start(&home)?;
    let scan = host.call(&json!({"op":"cacheScan"}))?["operationId"].clone();
    wait(&host, &json!({"op":"cacheStatus","operationId":scan}), |r| r["phase"] == "complete")?;
    let page = host.call(&json!({"op":"cachePage","scanId":scan,"source":"game_install","offset":0}))?;
    let items = page["items"].as_array().context("缺少缓存清单")?;
    for leaf in ["plan.json", "transfer.json", "request.json"] {
        assert!(items.iter().any(|r| r["name"] == leaf && r["selectable"] == false));
    }
    assert!(items.iter().all(|r| r["name"] != PROGRESS));
    host.shutdown()?;
    assert!(file.is_dir());
    Ok(())
}
