//! 在隔离 HOME 调用真实助手，分别验证回执读取和文件发布的边界。
use super::{Home, Result, Value, json, move_fixture, publication::compile_config_fault, read_fixture, write_fixture};
use anyhow::Context;
use rusqlite::Connection;
use ssmt4_linux::metadata::DIAGNOSTIC_EXPORT_INPUT_LIMIT;
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
    process::{Command, Output, Stdio},
};

const PREVIEW: &[&str] = &["ui-metadata", "diagnostic-report"];
const EXPORT: &[&str] = &["ui-metadata", "export-report"];
// 同一个固定文件名在各测试的独立 HOME 内可重复使用，不共享目标文件。
const ID: &str = "f7d96481-19d2-4e50-9a6c-b7d88ae93a91";
const LEAF: &str = "ssmt4-diagnostic-f7d96481-19d2-4e50-9a6c-b7d88ae93a91.json";

fn preview(home: &Home) -> Result<String> {
    // 导出接受同一份有界预览正文，而不是任意的 JSON 或项目状态。
    let response = home.json(PREVIEW)?;
    let text = response["text"].as_str().context("缺少预览正文")?;
    assert_eq!(response, json!({"text": text}));
    assert!(text.len() <= 64 * 1024 && text.ends_with('\n'));
    Ok(text.to_owned())
}

fn report(home: &Home) -> Result<Value> {
    // 检查完整 JSON 语义，不依赖用户界面的文本渲染。
    Ok(serde_json::from_str(&preview(home)?)?)
}

fn update_receipt(db: &Connection, text: &str) -> Result {
    let changed = db.execute("INSERT OR REPLACE INTO state (name,value) VALUES ('report',?)", [text])?;
    assert_eq!(changed, 1);
    Ok(())
}

#[test]
fn diagnostic_report_projects_saved_receipt_without_private_values_or_writes() -> Result {
    let home = Home::new()?;
    home.ok(&[], None)?;
    let index = home.metadata().join("index.sqlite3");
    let db = Connection::open(&index)?;
    // 首先核对真实启动保存的回执；导出层不能用预设模式替代实际模式。
    let raw: String = db.query_row("SELECT value FROM state WHERE name='report'", [], |r| r.get(0))?;
    let saved: Value = serde_json::from_str(&raw)?;
    let generated = report(&home)?;
    assert_eq!(generated["receipt"]["status"], "saved");
    assert_eq!(generated["receipt"]["mode"], saved["mode"]);
    assert!(!generated["receipt"]["counts"].as_array().context("缺少对象计数")?.is_empty());

    // 混合合法与未知类别、可分类状态和私有详情，验证投影仅保留允许的计数。
    let cached = json!({
        "mode": "recovery", "reportId": "c4951cdd93ca445fed03cbf3a5a2c334b283cb7fb4efbc8e8db2c4c5e753e306a",
        "sessionId": "c07649cc-e29c-40ab-95d9-163b56cc73b2", "directory": home.metadata(), "pending": true,
        "rebuild": {"path":"/fixture-private/game.db", "token":"fixture-private-token"},
        "items": [
            {"kind":"config-home-games", "state":"changed", "key":"private-valid-key", "source":"trusted", "id":ID},
            {"kind":"config-game", "state":"changed", "key":"another-valid-key", "fields":["private-field"], "generation":42},
            {"kind":"credential", "state":"excluded", "key":"private-auth-provider"},
            {"kind":"program-sources", "state":"runtime-pending", "reason":"dataRecovery.reason.resourceBusy"},
            {"kind":"database", "state":"private-valid-state", "reason":"private local error"},
            {"kind":"private-looking-kind", "state":"missing", "observed":{"path":"/fixture-private/other"}},
            {"kind":"mystery-kind", "state":"unrecognized", "sessionId":ID}
        ]
    });
    update_receipt(&db, &cached.to_string())?;
    drop(db);
    // 关闭写连接后记录本地快照，预览过程不得由打开副作用改写数据库或配置。
    let before = read_fixture(&index)?;
    let config = read_fixture(home.conf())?;
    let entry_count = fs::read_dir(home.metadata())?.count();
    let text = preview(&home)?;
    assert!(text.starts_with("{\n  \"schemaVersion\""));
    // 计数基于公开桶合并；不明字段不应成为新的展示维度。
    assert_eq!(
        serde_json::from_str::<Value>(&text)?,
        json!({"schemaVersion":1,"receipt":{
            "status":"saved","mode":"recovery","counts":[
                {"category":"configuration","state":"changed","count":2},
                {"category":"database","state":"unknown","count":1},
                {"category":"resources","state":"runtime-pending","count":1},
                {"category":"unknown","state":"missing","count":1},
                {"category":"unknown","state":"unknown","count":1}
            ]
        }})
    );
    assert_eq!(read_fixture(&index)?, before);
    assert_eq!(read_fixture(home.conf())?, config);
    assert_eq!(fs::read_dir(home.metadata())?.count(), entry_count);
    Ok(())
}

#[test]
fn diagnostic_report_distinguishes_missing_unrecorded_and_unavailable() -> Result {
    let home = Home::new()?;
    let expects = |status| json!({"schemaVersion":1,"receipt":{"status":status}});
    // 没有固定库与已有可读但无回执的库，状态码不同且均无副作用。
    assert_eq!(report(&home)?, expects("missingStore"));
    assert_eq!(fs::read_dir(home.0.path())?.count(), 0);

    home.ok(&[], None)?;
    let index = home.metadata().join("index.sqlite3");
    let db = Connection::open(&index)?;
    db.execute("DELETE FROM state WHERE name='report'", [])?;
    let before = read_fixture(&index)?;
    assert_eq!(report(&home)?, expects("noReceipt"));
    assert_eq!(read_fixture(&index)?, before);
    // 格式错误不能冒充正常检查；合法前缀或仅以空白超长的记录也不能被截短接受。
    for text in ["{\"mode\":\"normal\"}".into(), format!("{{\"mode\":\"normal\",\"items\":[]}}{}", " ".repeat(4 * 1024 * 1024))] {
        update_receipt(&db, &text)?;
        assert_eq!(report(&home)?, expects("unavailable"));
    }
    drop(db);
    // 已登记的恢复库变坏或移走，与从未建立可信根不同。
    write_fixture(&index, b"fixture-private corrupt indexed data")?;
    assert_eq!(report(&home)?, expects("unavailable"));
    assert_eq!(read_fixture(&index)?, b"fixture-private corrupt indexed data");
    move_fixture(home.metadata(), home.0.path().join("retained"))?;
    assert_eq!(report(&home)?, expects("unavailable"));
    assert!(!home.metadata().try_exists()?);
    Ok(())
}

fn export_request(directory: &Path, text: &str) -> Result<Value> {
    // 模拟系统选择器提供的已选目录证据，不用可重指的名字作为唯一授权。
    let stamp = fs::metadata(directory)?;
    Ok(json!({"directory":directory,"device":stamp.dev().to_string(),"inode":stamp.ino().to_string(),"id":ID,"text":text}))
}

fn expect_refused(output: Output) -> Result {
    // 未获准的请求不应泄漏选择路径或解释具体隐私字段。
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = std::str::from_utf8(&output.stderr)?.trim();
    assert!(matches!(stderr, "诊断摘要导出请求无效" | "无法保存诊断摘要"), "非固定错误文本: {stderr}");
    Ok(())
}

#[test]
fn diagnostic_report_export_preserves_preview_bytes_and_never_overwrites() -> Result {
    let home = Home::new()?;
    home.ok(&[], None)?;
    let directory = home.0.path().join("所选的私密目录");
    fs::create_dir(&directory)?;
    let text = preview(&home)?;
    let request = export_request(&directory, &text)?;
    let saved = home.ok(EXPORT, Some(&request))?;
    assert_eq!(serde_json::from_slice::<Value>(&saved.stdout)?, json!({"status":"saved"}));
    // 除核对原文字节，还验证落地文件从创建之初就是用户私有的。
    let file = directory.join(LEAF);
    assert_eq!(read_fixture(&file)?, text.as_bytes());
    assert_eq!(fs::metadata(&file)?.mode() & 0o077, 0);

    // 已有目标不能覆盖，符号链接也不能把发布引向同名之外。
    write_fixture(&file, b"private original")?;
    expect_refused(home.run(EXPORT, Some(&request))?)?;
    assert_eq!(read_fixture(&file)?, b"private original");
    let original = home.0.path().join("old private file");
    move_fixture(&file, &original)?;
    symlink(&original, &file)?;
    expect_refused(home.run(EXPORT, Some(&request))?)?;
    assert_eq!(fs::read_link(&file)?, original);
    assert_eq!(read_fixture(&original)?, b"private original");
    // 拒绝不得遗留额外文件，原始名字仍保持链接且链接目标未被替换。
    assert_eq!(fs::read_dir(directory)?.count(), 1);
    Ok(())
}

#[test]
fn diagnostic_report_export_refuses_non_summary_or_unbounded_input() -> Result {
    let home = Home::new()?;
    let directory = home.0.path().join("private export destination");
    fs::create_dir(&directory)?;
    let mut request = export_request(&directory, &preview(&home)?)?;
    // 结构合法的 JSON 也可能包含私有扩展、重复键或伪造桶。
    for private in [
        "{\"schemaVersion\":1,\"receipt\":{\"status\":\"missingStore\",\"path\":\"/private-extra\"}}\n",
        "{\"schemaVersion\":1,\"receipt\":{\"status\":\"missingStore\"},\"receipt\":{\"status\":\"missingStore\"}}\n",
        "{\"schemaVersion\":1,\"receipt\":{\"status\":\"saved\",\"mode\":\"normal\",\"counts\":[{\"category\":\"database\",\"state\":\"changed\",\"count\":1,\"key\":\"valid-but-private\"}]}}\n",
        "{\"schemaVersion\":1,\"receipt\":{\"status\":\"saved\",\"mode\":\"normal\",\"counts\":[{\"category\":\"database\",\"state\":\"changed\",\"count\":1},{\"category\":\"database\",\"state\":\"changed\",\"count\":998}]}}\n",
        "{\"schemaVersion\":1,\"receipt\":{\"status\":\"missingStore\"}}\n{}\n",
        "[1,{\"status\":\"missingStore\"}]\n",
    ] {
        request["text"] = json!(private);
        expect_refused(home.run(EXPORT, Some(&request))?)?;
    }
    let text = preview(&home)?;
    // 逐一覆盖原文规范、正文长度和外层输入上限，均不建立导出文件。
    request["text"] = json!(format!(" {text}"));
    expect_refused(home.run(EXPORT, Some(&request))?)?;
    request["text"] = json!(format!("{}{text}", " ".repeat(64 * 1024)));
    expect_refused(home.run(EXPORT, Some(&request))?)?;
    request["text"] = json!(text);
    let mut bytes = serde_json::to_vec(&request)?;
    bytes.resize(DIAGNOSTIC_EXPORT_INPUT_LIMIT + 1, b' ');
    expect_refused(raw_export(home.command(), &bytes)?)?;
    home.reject(&["ui-metadata", "diagnostic-report", "private-argument"])?;
    home.reject(&["ui-metadata", "export-report", "private-argument"])?;
    assert_eq!(fs::read_dir(directory)?.count(), 0);
    Ok(())
}

#[test]
fn diagnostic_report_export_requires_selected_directory_identity_without_links() -> Result {
    let home = Home::new()?;
    let selected = home.0.path().join("private-selected-dir");
    let original = home.0.path().join("private-original-dir");
    fs::create_dir(&selected)?;
    let request = export_request(&selected, &preview(&home)?)?;
    // 目录、设备、报告 ID 都从已确认的请求解析，不能使用路径成分。
    for (field, bad) in [("directory", "relative"), ("device", "+1"), ("id", "../private-file")] {
        let mut changed = request.clone();
        changed[field] = json!(bad);
        expect_refused(home.run(EXPORT, Some(&changed))?)?;
    }
    let mut changed = request.clone();
    changed["id"] = json!(ID.to_uppercase());
    expect_refused(home.run(EXPORT, Some(&changed))?)?;
    // 预览后的同名替换拥有不同 inode，不能借先前的选择授权。
    move_fixture(&selected, &original)?;
    fs::create_dir(&selected)?;
    expect_refused(home.run(EXPORT, Some(&request))?)?;
    assert_eq!(fs::read_dir(&selected)?.count(), 0);
    fs::remove_dir(&selected)?;
    // 末级与父级链接分别拒绝，真实目标内容始终为空。
    symlink(&original, &selected)?;
    expect_refused(home.run(EXPORT, Some(&request))?)?;
    let ancestor = home.0.path().join("private-alias");
    symlink(home.0.path(), &ancestor)?;
    changed = request;
    changed["directory"] = json!(ancestor.join(original.file_name().context("目标目录缺少名称")?));
    expect_refused(home.run(EXPORT, Some(&changed))?)?;
    assert_eq!(fs::read_dir(original)?.count(), 0);
    Ok(())
}

fn raw_export(mut cmd: Command, bytes: &[u8]) -> Result<Output> {
    let mut helper = cmd.args(EXPORT).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let sent = helper.stdin.take().context("未分配导出标准输入")?.write_all(bytes);
    // 即使助手在读取完输入前终止，也回收进程并报告真实输出。
    let output = helper.wait_with_output()?;
    sent?;
    Ok(output)
}

#[test]
fn diagnostic_report_export_distinguishes_fsync_failures_at_publication() -> Result {
    let home = Home::new()?;
    let text = preview(&home)?;
    let shim = home.0.path().join("config-fault.so");
    compile_config_fault(&shim)?;

    let directory = home.0.path().join("private-sync-faults");
    fs::create_dir(&directory)?;
    let target = directory.join(LEAF);
    let input = serde_json::to_vec(&export_request(&directory, &text)?)?;
    // 同一份请求逐次触发文件同步和目录同步故障，验证发布阶段的区别。
    let fault = |phase| {
        let mut cmd = home.command();
        cmd.env("LD_PRELOAD", &shim)
            .env("SSMT4_TEST_CONFIG_FAULT_HELPER", &home.1)
            .env("SSMT4_TEST_CONFIG_FAULT_TARGET", &target)
            .env("SSMT4_TEST_CONFIG_FAULT_PHASE", phase);
        raw_export(cmd, &input)
    };
    expect_refused(fault("before")?)?;
    assert_eq!(fs::read_dir(&directory)?.count(), 0);
    // 同步目录失败时文件已经出现；只能回报尚未确保持久化，不可再创建一份。
    let after = fault("after")?;
    assert!(after.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&after.stdout)?, json!({"status":"publishedUnsynced"}));
    assert_eq!(read_fixture(target)?, text.as_bytes());
    assert_eq!(fs::read_dir(directory)?.count(), 1);
    Ok(())
}

// 桌面调用只提交宿主冻结的预览和文件夹，目录句柄和目标名称完全由后端持有。
#[test]
fn diagnostic_report_window_uses_exact_preview_even_after_the_store_changes() -> Result {
    let home = Home::new()?;
    let command = &["ui-metadata", "diagnostic-preview"];
    let save = &["ui-metadata", "diagnostic-save"];
    let report = home.json(command)?;
    assert_eq!(report["receipt"], "missingStore");
    let text = preview(&home)?;
    assert_eq!(report["text"], text);
    let id = report["id"].as_str().context("预览没有编号")?;
    // 同一回执多次预览的字节一致，但各次授权互不相通。
    let next = home.json(command)?;
    assert_ne!(next["id"], id);
    assert_eq!(next["text"], text);
    let name = format!("ssmt4-diagnostic-{id}.json");
    home.ok(&[], None)?;
    // 预览之后产生了新的检查记录；保存必须保持用户已经看到的内容。
    assert_ne!(preview(&home)?, text);
    let directory = home.0.path().join("private-window");
    let request = json!({"directory":directory,"id":id,"text":text});
    // 缺失的目录和目录链接都在首次创建文件之前失败。
    let attempt = || -> Result<Value> { Ok(serde_json::from_slice(&home.ok(save, Some(&request))?.stdout)?) };
    assert_eq!(attempt()?, json!({"retry":true}));
    symlink(home.0.path(), &directory)?;
    assert_eq!(attempt()?, json!({"retry":true}));
    assert!(!home.0.path().join(&name).try_exists()?);
    fs::remove_file(&directory)?;
    fs::create_dir(&directory)?;
    assert_eq!(attempt()?, json!({"status":"saved","filename":name}));
    let file = directory.join(name);
    assert_eq!(read_fixture(&file)?, text.as_bytes());
    assert_eq!(fs::metadata(&file)?.mode() & 0o777, 0o600);
    // 一旦发布，任何重试都不能覆盖该名称或额外生成文件。
    write_fixture(&file, b"private original")?;
    expect_refused(home.run(save, Some(&request))?)?;
    assert_eq!(read_fixture(file)?, b"private original");
    assert_eq!(fs::read_dir(directory)?.count(), 1);
    Ok(())
}

#[test]
fn diagnostic_report_window_rejects_custom_names_and_noncanonical_text() -> Result {
    let home = Home::new()?;
    let save = &["ui-metadata", "diagnostic-save"];
    let directory = home.0.path().join("private-window");
    fs::create_dir(&directory)?;
    let text = preview(&home)?;
    // 窗口协议下不能更改目标名称、追加敏感字段或使用路径作为 ID。
    for (field, value) in [("filename", "new.json"), ("id", "../private-file"), ("text", "{}\n"), ("text", "{\n")] {
        let mut input = json!({"directory":directory,"id":ID,"text":text});
        input[field] = json!(value);
        expect_refused(home.run(save, Some(&input))?)?;
    }
    assert_eq!(fs::read_dir(directory)?.count(), 0);
    Ok(())
}
