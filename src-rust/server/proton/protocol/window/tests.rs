//! 对业务分派注入固定结果，验证请求校验发生在执行之前，回执校验发生在进入窗口之前。

use super::*;

// 保留真实 JSON 编码和借用的原始正文，以覆盖线上枚举反序列化。
fn call(window: &str, request: &Value, run: impl FnOnce() -> io::Result<Value>) -> io::Result<Value> {
    let wire = json!({"window":window, "request":request}).to_string();
    let envelope: Envelope = serde_json::from_str(&wire)?;
    envelope.respond(run)
}

fn download(request: &Value, value: Value) -> Value {
    call("downloads", request, || Ok(value)).unwrap()
}

// 协议冲突统一报告无效回执，不能误判为未接单而反复执行写命令。
fn invalid(request: &Value, value: Value) {
    assert_eq!(download(request, value)["errorCode"], "DOWNLOAD_INVALID_REPLY");
}

#[test]
fn channels_reject_unrelated_requests_before_submitting_work() {
    // 同一动作可以在一条通道合法、另一条通道越权，不能以命令名推断权限。
    for (window, request) in [
        ("cache", json!({"op":"clearHistory"})),
        ("downloads", json!({"op":"cacheScan"})),
        ("game-verification", json!({"op":"uninstallGame","gameId":"fixture","jobId":"1"})),
        ("downloads", json!({"op":"gameVerificationStatus","gameId":"fixture","jobId":"1","runId":"2"})),
        ("downloads", json!({"op":"list","scope":"active","cursor":null})),
        ("downloads", json!({"op":"list","scope":{"active":null}})),
        ("downloads", json!({"op":"enqueue","kind":{"proton":null},"releaseId":"v1"})),
        ("downloads", json!({"op":"gameStatus","gameId":"../game"})),
        ("downloads", json!({"op":"bindGameDirectory","gameId":"g","channel":"","root":"/tmp","entry":"../game"})),
        ("downloads", json!({"op":"enqueue","kind":"proton","releaseId":"../pkg"})),
        ("downloads", json!({"op":"enqueueLoaderRelease","source":"../lib","version":"1"})),
    ] {
        let reply = call(window, &request, || panic!("不应分派 {request}")).unwrap();
        assert_eq!(reply, json!({"rejected":true}));
    }
}

#[test]
fn attachments_match_source_version_and_workspace() {
    // 一次只错配来源版本或库种类，防止某项约束被其他判断掩盖。
    let request = json!({"op":"enqueueLoaderRelease","source":"fixture","version":"v2"});
    let job = json!({"kind":"migoto","releaseId":"fixture:v2"});
    assert_eq!(download(&request, job.clone())["value"], job);
    let legacy = json!({"op":"enqueueMigoto","source":"fixture","version":"v2"});
    assert_eq!(download(&legacy, job.clone())["value"], job);
    invalid(&request, json!({"kind":"migoto","releaseId":"fixture:v1"}));
    invalid(&request, json!({"kind":"proton","releaseId":"fixture:v2"}));
    // 授权只影响这次附件请求，来源与许可保持独立，资源能力由业务服务核对。
    let mut remote = json!({"op":"enqueueRemoteMod","game":"demo","task":"9007199254740993","workspace":"dx12",
        "provider":"fixture-mirror","item":12,"file":42,"name":"fixture"});
    let row = json!({"kind":"remoteMod","releaseId":"demo:9007199254740993:dx12:fixture-mirror:12:42"});
    // 省略许可仍可入队，显式空许可不能被当作缺省处理。
    assert_eq!(download(&remote, row.clone())["value"], row);
    remote["grant"] = Value::Null;
    assert_eq!(call("downloads", &remote, || panic!("空许可不应进入队列")).unwrap(), json!({"rejected":true}));
    remote["grant"] = json!("scheme://example");
    assert_eq!(download(&remote, row.clone()), json!({"value":row}));
    // 同一附件可以安装到两个工作区，检查附件号也要同时核对工作区。
    for (field, wrong) in [("file", json!(43)), ("workspace", json!("dx11"))] {
        let mut other = remote.clone();
        other[field] = wrong;
        invalid(&other, row.clone());
    }
    remote["grant"] = json!("x".repeat(2049));
    assert_eq!(call("downloads", &remote, || panic!("不能转交超长许可")).unwrap(), json!({"rejected":true}));
}

#[test]
fn launcher_has_a_separate_job_and_local_target() {
    let request = json!({"op":"enqueueLauncherInstaller","gameId":"fixture","jobId":"1"});
    // 下载摘要与安装号分别匹配，回执使用专属下载号。
    let hash = "ab".repeat(32);
    let row =
        json!({"kind":"launcherInstaller","releaseId":format!("fixture:1:{hash}"),"jobId":"2","destinationPath":"/cache/2/setup.exe"});
    assert_eq!(download(&request, row.clone())["value"], row);
    for (key, value) in [("jobId", "1"), ("destinationPath", "setup.exe"), ("releaseId", &format!("other:1:{hash}"))] {
        let mut bad = row.clone();
        bad[key] = json!(value);
        invalid(&request, bad);
    }
}

#[test]
fn verification_matches_the_exact_run() {
    let request = json!({"op":"gameVerificationStatus","gameId":"fixture","jobId":"1","runId":"5"});
    // 已完成的校验需要明确的计数，其他轮次的进度不能代替这次结果。
    let done = json!({"action":"verify","jobId":"1","runId":"5","phase":"complete","verifiedFiles":1});
    let response = |row: &Value| call("game-verification", &request, || Ok(row.clone())).unwrap();
    assert_eq!(response(&done)["value"], done);
    for key in ["verifiedFiles", "runId", "action"] {
        let mut bad = done.clone();
        bad[key] = match key {
            "runId" => json!("6"),
            "action" => json!("apply"),
            _ => Value::Null,
        };
        assert_eq!(response(&bad)["errorCode"], "DOWNLOAD_INVALID_REPLY");
    }
}

#[test]
fn status_preserves_errors_and_checks_import_state() {
    let request = json!({"op":"gameStatus","gameId":"fixture"});
    // 外盘离线时保留含错误信息的原始安装状态，不向页面报告未安装。
    let mut status = json!({"gameId":"fixture","imported":{"state":"offline","entry":"","associated":true},"error":"缺少安装位置"});
    assert_eq!(download(&request, status.clone()), json!({"value":status,"embedded":true}));
    status["imported"]["state"] = json!("unrecognized");
    invalid(&request, status.clone());
    status["imported"] = Value::Null;
    status["externalUpdate"] = json!({"phase":"downloaded"});
    invalid(&request, status);
    // 预览回执没有 jobId，不要求它伪装成任务行。
    let preview = json!({"op":"previewRules","gameId":"fixture","jobId":"7"});
    let rules = json!({"revision":"read-only","rules":[]});
    assert_eq!(download(&preview, rules.clone())["value"], rules);
}

#[test]
fn file_pages_match_plan_size_and_actions() {
    // 对同一文件，原地更新可替换，受管补件仅允许填充空槽。
    let mut request = json!({"op":"gameDirectoryUpdateFiles","gameId":"fixture","jobId":"2","token":"ab".repeat(16),"offset":0});
    let replace = json!({"path":"assets/file.pak","kind":"replace"});
    let page = json!({"items":[replace],"total":1});
    assert_eq!(download(&request, page.clone())["value"], page);
    invalid(&request, json!({"items":vec![replace;101],"total":101}));
    invalid(&request, json!({"items":[{"kind":"add","path":"../escape"}],"total":1}));
    // 末页的大小必须对应剩余文件，不能沿用第一页的完整容量。
    request["offset"] = json!(100);
    assert_eq!(download(&request, json!({"items":[],"total":100}))["value"]["total"], 100);
    invalid(&request, json!({"items":[],"total":101}));
    request["offset"] = json!(0);
    request["op"] = json!("repairFiles");
    invalid(&request, page);
}

#[test]
fn repair_cannot_reuse_or_contradict_an_installation() {
    let request = json!({"op":"gameStatus","gameId":"fixture"});
    let ready = json!({"jobId":"1","phase":"ready","version":"1.2.3","missingFiles":1,"downloadBytes":0});
    let installed = json!({"jobId":"1","gameDir":"/installation","channel":"preview","quality":""});
    let mut status = json!({"gameId":"fixture","installed":installed,"repair":ready});
    assert_eq!(download(&request, status.clone())["value"], status);
    // 每例只修改一个条件，避免错误任务号掩盖进度和文件数错误。
    for patch in [
        json!({"jobId":"2"}),
        json!({"phase":"unknown"}),
        json!({"missingFiles":0}),
        json!({"phase":"complete","error":"write failed"}),
        json!({"phase":"publisherOnly"}),
        json!({"version":""}),
        json!({"phase":"applying","progress":{"stage":"scanning","completed":0,"total":1}}),
        json!({"phase":"applying","progress":{"stage":"writing","completed":2,"total":1}}),
        json!({"phase":"applying","progress":{"stage":"writing","completed":1,"total":1,"fileSize":2,"fileBytes":1}}),
    ] {
        let mut bad = status.clone();
        bad["repair"].as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
        invalid(&request, bad);
    }
    // 登记消失后不能沿用旧安装的补件计划。
    status["installed"] = Value::Null;
    invalid(&request, status);
}

#[test]
fn expired_scans_only_skip_poll_diagnostics() {
    // 同一过期码用于查询和主动动作时，只有查询可静默恢复。
    let expired = || Err(io::Error::other(crate::UiIssue::new("CACHE_SCAN_EXPIRED", "扫描已过期")));
    // 设置、成员和进度使用不同的原生请求枚举，诊断策略只取决于操作是否只读。
    let queries = [
        json!({"op":"cacheStatus","operationId":"12-abc-1"}),
        json!({"op":"cachePolicy"}),
        json!({"op":"cacheMembers","scanId":"1-2-3","cursor":{"id":"0","offset":0}}),
    ];
    let response = json!({"error":"扫描已过期","errorCode":"CACHE_SCAN_EXPIRED","expected":true});
    for request in queries {
        assert_eq!(call("cache", &request, expired).unwrap(), response);
    }
    // 即使省略外层诊断号，涉及变更的命令也不能静默吞掉过期故障。
    let commands = [
        json!({"op":"cacheCleanSafe","scanId":"12-abc-1"}),
        json!({"op":"cacheCleanConfirm","previewId":"1-2-3","confirmed":true}),
        json!({"op":"cacheSavePolicy","policy":{"enabled":true,"limitGiB":1,"retentionDays":0,"onStartup":false}}),
    ];
    for request in commands {
        assert!(call("cache", &request, expired).is_err());
    }
}
