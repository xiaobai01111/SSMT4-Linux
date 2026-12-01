//! 下载宿主的真实事务与只读历史分页共享临时 HOME，不向业务库回放。
use super::{
    Home, Result,
    business_db::{db, row},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::Shutdown,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    process::{Child, Command, Stdio},
    time::Duration,
};

const DOWNLOAD: &str = "download-history";
const CLEAR: &str = "download-history-state";
const MAINTENANCE: &str = "maintenance-history";
// 父、子任务都超出 JS 安全整数；比较的是原始 64 位十进制字符串。
const PARENT: i64 = 9_007_199_254_741_201;
const RETRY: i64 = PARENT + 1;
const SECRET: &str = "history-fixture-credential";

// 启动真正的宿主，让重试结算与维护中断经过原来的业务写者。
struct Host {
    child: Child,
    socket: String,
}
impl Host {
    fn start(h: &Home) -> Result<Self> {
        let child = Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"))
            .arg("download-center-host")
            .env("HOME", h.0.path())
            .env("XDG_CONFIG_HOME", h.0.path().join("xdg"))
            .current_dir(h.0.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut host = Self { child, socket: String::new() };
        let mut ready = String::new();
        // 首行必须由已就绪的实际套接字回报，不能猜测 socket 路径。
        let stdout = host.child.stdout.take().ok_or("下载宿主没有 stdout")?;
        BufReader::new(stdout).read_line(&mut ready)?;
        let info: Value = serde_json::from_str(&ready)?;
        host.socket = info["socket"].as_str().ok_or("下载宿主未报告套接字")?.to_owned();
        Ok(host)
    }
    fn call(&self, request: &Value) -> Result<Value> {
        let mut stream = UnixStream::connect(&self.socket)?;
        // 请求未返回时让用例失败，不让坏宿主阻塞整目标。
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        serde_json::to_writer(&mut stream, request)?;
        stream.write_all(b"\n")?;
        // 半关闭只结束请求，不关闭读端；必须收到宿主实际返回的一整行。
        stream.shutdown(Shutdown::Write)?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        let mut reply: Value = serde_json::from_str(&line)?;
        let value = reply.as_object_mut().and_then(|fields| fields.remove("value"));
        value.ok_or_else(|| format!("下载宿主未返回结果：{reply}").into())
    }
    fn shutdown(mut self) -> Result {
        // 明确关闭 stdin，让宿主结清后退出；Drop 仅防止断言失败遗留进程。
        drop(self.child.stdin.take());
        assert!(self.child.wait()?.success());
        Ok(())
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// 按回执游标分页而不是按任务号分页，允许同一任务有隐藏前后的两代。
fn archive(h: &Home) -> Result<Vec<Value>> {
    let mut page = h.json(&["ui-metadata", "history"])?;
    let mut rows = std::mem::take(page["rows"].as_array_mut().expect("缺少首批归档"));
    while let Some(next) = page["nextCursor"].as_str() {
        assert_eq!(rows.last().unwrap()["cursor"], next);
        page = h.json(&["ui-metadata", "history", next])?;
        rows.append(page["rows"].as_array_mut().unwrap());
    }
    // 跨页边界也要求严格递减，而非只检查每一页内部的顺序。
    assert!(rows.windows(2).all(|pair| {
        let seq = |r: &Value| r["cursor"].as_str().expect("游标必须为字符串").parse::<i64>().expect("游标必须是 64 位整数");
        seq(&pair[0]) > seq(&pair[1])
    }));
    Ok(rows)
}

fn fixture(h: &Home) -> Result {
    // 先建立源表结构，再在同一事务中制造旧终态；下一次正常启动才会纳入归档。
    h.ok(&["storage-bootstrap"], None)?;
    let mut source = Connection::open(db(h))?;
    let tx = source.transaction()?;
    // 原表包含故意带凭据的字段；归档只保留布尔错误摘要和可公开计量。
    let stages = tx.execute(
        "INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total,progress)
        VALUES(?1,'downloading','',100,130,2,8,?2), (?1,'verifying','hashing',130,150,5,8,?2)",
        (PARENT, format!(r#"{{"request":"https://user:{SECRET}@example.invalid/"}}"#)),
    )?;
    assert_eq!(stages, 2);
    let failed=tx.execute("INSERT INTO install_history(job_id,kind,release_id,phase,display_name,error) VALUES(?1,'dxvk','dxvk.fixture','failed','Fixture',?2)", (PARENT,format!("https://user:{SECRET}@example.invalid/")))?;
    assert_eq!(failed, 1);
    // 额外回执跨越 50 行页大小，检验游标没有遗漏或重复。
    for id in 1..=51 {
        let cancelled = tx.execute(
            "INSERT INTO install_history(job_id,kind,release_id,phase,display_name) VALUES(?1,'proton','older','cancelled','Older')",
            [id],
        )?;
        assert_eq!(cancelled, 1);
    }
    let committed = tx.commit();
    committed.map_err(|e| format!("历史夹具提交失败：{e}"))?;
    h.ok(&[], None).map(drop)
}

#[test]
fn terminal_retry_clear_and_interrupted_maintenance_create_read_only_revisions() -> Result {
    let h = Home::new()?;
    fixture(&h)?;
    let parent = PARENT.to_string();
    let retry = RETRY.to_string();
    let first = h.json(&["ui-metadata", "history"])?;
    assert_eq!(first["rows"].as_array().unwrap().len(), 50);
    assert!(first["nextCursor"].is_string());
    assert!(first["rows"].as_array().unwrap().iter().any(|r| r["jobId"].as_str() == Some(parent.as_str()) && r["stageCount"] == 3));

    // 让宿主读旧版重试日志并重新结算，不能直接向归档写入期望记录。
    let cache = h.root().join("cache").join(RETRY.to_string());
    fs::create_dir_all(&cache)?;
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700))?;
    let journal = cache.join("job.json");
    // 使用独占新文件，意外存在的旧日志不能作为本次重试的起点。
    let file = fs::File::create_new(&journal)?;
    serde_json::to_writer(
        file,
        &json!({"id":RETRY,"kind":"dxvk","release_id":"dxvk.fixture",
        "phase":"cancelled","release":null,"work_name":null,"retry_of":PARENT}),
    )?;
    fs::set_permissions(journal, fs::Permissions::from_mode(0o600))?;
    {
        let source = Connection::open(db(&h))?;
        let running =
            json!({"jobId":PARENT.to_string(),"action":"verify","phase":"running","processedFiles":5,"verifiedFiles":null,"error":null});
        let inserted =
            source.execute("INSERT INTO game_maintenance_runs VALUES(1,'fixture',?1,'',?2,100)", (PARENT, running.to_string()))?;
        assert_eq!(inserted, 1);
        // 只有活动身份落盘、传输器尚未接单；重启须把中断写入同一份下载历史。
        let record = json!({"id":70,"release_id":"fixture:1:installer","filename":"setup.exe","size":128});
        let queued = source.execute(
            "INSERT INTO download_tasks(job_id,kind,record,updated_ns) VALUES(70,'launcher_installer',?1,0)",
            [record.to_string()],
        );
        assert_eq!(queued.map_err(|e| format!("登记中断的启动器任务失败：{e}"))?, 1);
    }
    assert!(archive(&h)?.iter().all(|r| r["kind"] != MAINTENANCE));
    // 启动前 running 不入档；宿主确认中断才生成历史的已结回执。
    let host = Host::start(&h)?;
    assert_eq!(host.call(&json!({"op":"get","jobId":RETRY.to_string()}))?["phase"], "cancelled");
    let rows = archive(&h)?;
    assert!(rows.iter().any(|r| r["jobId"].as_str() == Some(retry.as_str())
        && r["retryOf"].as_str() == Some(parent.as_str())
        && r["status"] == "cancelled"
        && r["hidden"] == false
        && r["stageCount"] == 1));
    assert!(rows.iter().any(|r| r["kind"] == MAINTENANCE
        && r["jobId"].as_str() == Some(parent.as_str())
        && r["runId"] == "1"
        && r["status"] == "interrupted"
        && r["action"] == "verify"));
    assert_eq!(host.call(&json!({"op":"clearHistory"}))?, Value::Null);
    let visible = host.call(&json!({"op":"list","scope":"history"}))?;
    assert_eq!(visible["items"], json!([]));
    assert_eq!(visible["historyRevision"], "1");
    host.shutdown()?;

    let rows = archive(&h)?;
    // 清空只隐藏最新一代；上一代仍可以按原时间线只读查看。
    let task = rows.iter().filter(|r| r["kind"] == DOWNLOAD && r["jobId"].as_str() == Some(retry.as_str())).collect::<Vec<_>>();
    assert_eq!(task.iter().map(|r| r["hidden"].as_bool().unwrap()).collect::<Vec<_>>(), [true, false]);
    let launcher = rows.iter().filter(|r| r["jobId"] == "70" && r["subjectKind"] == "launcher_installer" && r["status"] == "failed");
    assert_eq!(launcher.map(|r| r["hidden"].as_bool()).collect::<Vec<_>>(), [Some(true), Some(false)]);
    assert!(rows.iter().any(|r| r["kind"] == CLEAR && r["revision"] == "1" && r["jobId"].is_null()));
    // 不能只检查 UI 输出：即使页面已脱敏，固定库中的恢复原件也不得包含凭据。
    for object in fs::read_dir(h.metadata().join("objects"))? {
        let entry = object?;
        if entry.file_type()?.is_file() {
            let bytes = fs::read(entry.path())?;
            assert!(!String::from_utf8_lossy(&bytes).contains(SECRET));
        }
    }
    let report = h.check()?;
    assert_eq!(row(&report, DOWNLOAD, &RETRY.to_string())["state"], "consistent");
    assert_eq!(row(&report, CLEAR, "visibility")["state"], "consistent");
    assert_eq!(archive(&h)?.len(), rows.len());
    Ok(())
}

#[test]
fn replacing_database_keeps_archives_without_recreating_tasks_or_trigger_effects() -> Result {
    let h = Home::new()?;
    fixture(&h)?;
    // 固定库和源库分离：在移走源库前按用户看到的顺序保存整条时间线。
    let original_archive = archive(&h)?;
    // 主库离线替换后恢复结构，不导入归档中会触发业务副作用的旧回执。
    let parked = fs::rename(db(&h), h.0.path().join("original-history.sqlite3"));
    parked.map_err(|e| format!("模拟历史主库离线失败：{e}"))?;
    let report = h.check()?;
    let history = row(&report, DOWNLOAD, &PARENT.to_string());
    assert!(history["actions"].as_array().unwrap().iter().all(|a| a != "restore"));
    let preview = report["rebuild"]["items"].as_array().expect("缺少整库重建预览");
    assert!(preview.iter().any(|r| r["kind"] == DOWNLOAD && r["status"] == "archive"));
    h.ok(&["ui-metadata", "rebuild"], Some(&json!({"reportId":report["reportId"]})))?;
    let finished = h.json(&["ui-metadata", "apply"])?;
    assert!(finished["rebuiltAt"].is_number() && finished["pending"] == false);
    let source = Connection::open(db(&h))?;
    // 同时检查原表、可见视图和触发器的派生表，不能单凭历史页仍可打开断定没有重放。
    const REPLAYED: &str = "SELECT (SELECT count(*) FROM install_history)+(SELECT count(*) FROM visible_install_history)
        +(SELECT count(*) FROM task_stages)+(SELECT count(*) FROM component_job_retries)+(SELECT count(*) FROM game_maintenance_runs)";
    let rows: i64 = source.query_row(REPLAYED, [], |r| r.get(0))?;
    assert_eq!(rows, 0);
    assert_eq!(archive(&h)?, original_archive);
    Ok(())
}
