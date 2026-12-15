//! 下载宿主的真实事务与只读历史分页共享临时 HOME，不向业务库回放。
#[path = "history_fixture.rs"]
mod fixture_host;
// 游戏下载复用同一套生产宿主和数据库夹具，另行核对实际 HTTP 请求。
#[path = "game_progress.rs"]
mod game_progress;
use super::{Home, Result, business_db::db, legacy_object, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use fixture_host::{Host, archive};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt};

const DOWNLOAD: &str = "download-history";
const CLEAR: &str = "download-history-state";
const MAINTENANCE: &str = "maintenance-history";
// 父、子任务都超出 JS 安全整数；比较的是原始 64 位十进制字符串。
const PARENT: i64 = 9_007_199_254_741_201;
const RETRY: i64 = PARENT + 1;
const SECRET: &str = "history-fixture-credential";

fn fixture(h: &Home) -> Result {
    // 先建立源表结构，再在同一事务中制造终态和可能包含私密数据的进度。
    h.ok(&["storage-bootstrap"], None)?;
    let mut source = Connection::open(db(h))?;
    let tx = source.transaction()?;
    // 放入带凭据的旧业务行，检测首次播种是否误复制非关键数据。
    let stages = tx.execute(
        "INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total,progress)
        VALUES(?1,'downloading','',100,130,2,8,?2), (?1,'verifying','hashing',130,150,5,8,?2)",
        (PARENT, format!(r#"{{"request":"https://user:{SECRET}@example.invalid/"}}"#)),
    )?;
    assert_eq!(stages, 2);
    let failed = tx.execute(
        "INSERT INTO install_history(job_id,kind,release_id,phase,display_name,error) VALUES(?1,'dxvk','dxvk.fixture','failed','Fixture',?2)",
        (PARENT, format!("https://user:{SECRET}@example.invalid/")),
    );
    assert_eq!(failed.context("写入夹具的失败终态")?, 1);
    let committed = tx.commit();
    committed.context("提交旧业务表状态")?;
    h.ok(&[], None)?;
    assert!(archive(h)?.is_empty(), "旧业务历史不能在初始化时新归档");
    Ok(())
}

fn legacy_archive(h: &Home) -> Result {
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    // 摘要和实际文件的 inode 一并登记，归档读取必须走正式对象校验。
    let parent = PARENT.to_string();
    let digest = legacy_object(
        h,
        &index,
        &json!({
            "formatVersion":1, "jobId":parent, "subjectKind":"dxvk", "subjectId":"dxvk.fixture",
            "status":"failed", "hidden":false, "stages":[{}, {}, {}]
        }),
    )?;
    // 旧删除条目跨一页，仍按原始游标顺序展示。
    let deleted = index.execute(
        "WITH RECURSIVE ids(key) AS (VALUES(1) UNION ALL SELECT key+1 FROM ids WHERE key<51)
         INSERT INTO archive(kind,key,digest) SELECT ?1,key,NULL FROM ids",
        [DOWNLOAD],
    );
    assert_eq!(deleted.context("插入旧版归档删除记录")?, 51);
    let archived = index.execute("INSERT INTO archive(kind,key,digest) VALUES(?1,?2,?3)", (DOWNLOAD, &parent, &digest));
    assert_eq!(archived.context("保存只读历史夹具")?, 1);
    let added = index.execute("INSERT INTO heads(kind,key,current,generation) VALUES(?1,?2,?3,1)", (DOWNLOAD, &parent, &digest));
    assert_eq!(added.context("登记退休历史头")?, 1);
    Ok(())
}

#[test]
fn retry_clear_and_interrupted_maintenance_update_business_without_opening_archives() -> Result {
    let h = Home::new()?;
    fixture(&h)?;
    legacy_archive(&h)?;
    let original = archive(&h)?;
    let parent = PARENT.to_string();
    let first = h.json(&["ui-metadata", "history"])?;
    // 升级不改变页大小、精确任务号或可展示的阶段摘要。
    let rows = first["rows"].as_array().context("首批归档缺少条目")?;
    assert_eq!(rows.len(), 50);
    assert!(first["nextCursor"].is_string());
    assert!(rows.iter().any(|r| r["jobId"] == parent && r["stageCount"] == 3));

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
        let inserted = source.execute("INSERT INTO game_maintenance_runs VALUES(1,'fixture',?1,'',?2,100)", (PARENT, running.to_string()));
        assert_eq!(inserted.context("准备宿主中断的维护记录")?, 1);
        // 只有活动身份落盘、传输器尚未接单；重启须把中断写入同一份下载历史。
        let record = json!({"id":70,"release_id":"fixture:1:installer","filename":"setup.exe","size":128});
        let queued = source.execute(
            "INSERT INTO download_tasks(job_id,kind,record,updated_ns) VALUES(70,'launcher_installer',?1,0)",
            [record.to_string()],
        );
        assert_eq!(queued.map_err(|e| format!("登记中断的启动器任务失败：{e}"))?, 1);
    }
    // 标记仍在时移开恢复库，结算和清空必须只依赖健康业务库。
    let parked = h.0.path().join("history-metadata");
    move_fixture(h.metadata(), &parked)?;
    let host = Host::start(&h)?;
    assert_eq!(host.call(&json!({"op":"get","jobId":RETRY.to_string()}))?["phase"], "cancelled");
    assert_eq!(host.call(&json!({"op":"get","jobId":"70"}))?["phase"], "failed");
    assert_eq!(host.call(&json!({"op":"clearHistory"}))?, Value::Null);
    let visible = host.call(&json!({"op":"list","scope":"history"}))?;
    assert_eq!(visible["items"], json!([]));
    assert_eq!(visible["historyRevision"], "1");
    host.shutdown()?;

    assert!(!h.metadata().exists());
    move_fixture(parked, h.metadata())?;
    // 重试仍链接到业务库原来的失败任务，维护也仍由宿主落盘为中断。
    let conn = Connection::open(db(&h))?;
    let (parent, phase): (i64, String) = conn.query_row(
        "SELECT r.failed_job,json_extract(m.report,'$.phase') FROM component_job_retries r CROSS JOIN game_maintenance_runs m
         WHERE r.retry_job=?1 AND m.run_id=1",
        [RETRY],
        |row| row.try_into(),
    )?;
    assert_eq!((parent, phase.as_str()), (PARENT, "interrupted"));
    assert_eq!(archive(&h)?, original);
    // 不能只检查 UI 输出：即使页面已脱敏，固定库中的恢复原件也不得包含凭据。
    for object in fs::read_dir(h.metadata().join("objects"))? {
        let entry = object?;
        if entry.file_type()?.is_file() {
            let bytes = fs::read(entry.path())?;
            assert!(!String::from_utf8_lossy(&bytes).contains(SECRET));
        }
    }
    let report = h.check()?;
    let tested = report["items"].as_array().context("校验报告缺少条目")?;
    assert!(tested.iter().all(|r| r["kind"].as_str().is_some_and(|kind| ![DOWNLOAD, CLEAR, MAINTENANCE].contains(&kind))));
    Ok(())
}

#[test]
fn replacing_database_keeps_archives_without_recreating_tasks_or_trigger_effects() -> Result {
    let h = Home::new()?;
    fixture(&h)?;
    legacy_archive(&h)?;
    // 固定库和源库分离：在移走源库前按用户看到的顺序保存整条时间线。
    let original_archive = archive(&h)?;
    // 主库离线替换后恢复结构，不导入归档中会触发业务副作用的旧回执。
    move_fixture(db(&h), h.0.path().join("original-history.sqlite3"))?;
    let report = h.check()?;
    assert!(report["items"].as_array().context("校验报告缺少条目")?.iter().all(|r| r["kind"] != DOWNLOAD));
    let preview = report["rebuild"]["items"].as_array().context("缺少整库重建预览")?;
    assert!(preview.iter().all(|r| r["kind"] != DOWNLOAD));
    // 默认的 MiGoTo 设置是可选业务项；明确确认它，而不是借空选择跳过约束。
    let setting = preview.iter().find(|r| r["kind"] == "migoto_global").context("预览缺少 MiGoTo 设置")?;
    let id = setting["id"].as_str().context("MiGoTo 设置未通过核验")?;
    h.ok(&["ui-metadata", "rebuild"], Some(&json!({"reportId":report["reportId"],"items":[id]})))?;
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

#[test]
fn older_archive_entry_remains_read_only_when_the_newest_cannot_be_verified() -> Result {
    // 这份损坏只影响更新归档的证明链，不改变旧归档的业务归属。
    let h = Home::new()?;
    fixture(&h)?;
    legacy_archive(&h)?;
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    let parent = PARENT.to_string();
    let latest = legacy_object(
        &h,
        &index,
        &json!({
            "formatVersion":1, "jobId":parent, "subjectKind":"dxvk", "subjectId":"dxvk.fixture",
            "status":"failed", "hidden":false, "stages":[{}, {}, {}, {}]
        }),
    )?;
    index.execute("INSERT INTO archive(kind,key,digest) VALUES(?1,?2,?3)", (DOWNLOAD, &parent, &latest))?;
    drop(index);

    let page = h.json(&["ui-metadata", "history"])?;
    let rows = page["rows"].as_array().context("缺少新旧两条归档")?;
    assert_eq!(rows[0]["stageCount"], 4);
    assert_eq!(rows[1]["stageCount"], 3);
    assert_eq!(rows[0]["jobId"], rows[1]["jobId"]);
    let cursor = rows[0]["cursor"].as_str().context("缺少最近归档游标")?;
    let object = h.metadata().join("objects").join(latest);
    let live = read_fixture(db(&h))?;
    write_fixture(&object, b"damaged archived object")?;
    h.reject(&["ui-metadata", "history"])?;
    // 跳过坏归档只改变只读分页，不把之前的归档条目变成可发布目标。
    let older = h.json(&["ui-metadata", "history", cursor])?;
    assert_eq!(older["rows"][0], rows[1]);
    let report = h.check()?;
    assert!(!report["items"].as_array().context("缺少复查报告")?.iter().any(|item| item["kind"] == DOWNLOAD));
    let request = json!({"reportId":report["reportId"],"items":[{"id":older["rows"][0]["cursor"],"action":"restore"}]});
    assert!(!h.run(&["ui-metadata", "plan"], Some(&request))?.status.success());
    assert_eq!(h.json(&["ui-metadata", "status"])?["pending"], false);
    assert_eq!(read_fixture(&object)?, b"damaged archived object");
    assert_eq!(read_fixture(db(&h))?, live);
    Ok(())
}
