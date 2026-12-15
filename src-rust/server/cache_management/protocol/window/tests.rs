//! 窗口里的汇总、分页和执行状态都须属于当前快照；不依赖页面二次推断。

use super::*;
use serde_json::json;

// 未绑定具体执行号的读取仅需按操作类型核对快照。
fn check(op: &str, value: &Value) -> bool {
    Host::window_reply(&json!({"op":op}), value)
}

#[test]
fn batch_and_cursor_use_snapshot_identifiers() {
    // 操作传入真实字节串，覆盖原生协议反序列化与选择集上限。
    let allowed = |value: Value| Host::window_request(&value.to_string(), &value).is_some();
    let batch = |ids: Vec<&str>| json!({"op":"cachePreviewAdd","previewId":"a-b-c","ids":ids});
    assert!(allowed(batch(vec!["0"; 96])));
    for ids in [vec![], vec!["0"; 97], vec!["../0"], vec!["01"], vec!["18446744073709551616"]] {
        assert!(!allowed(batch(ids)));
    }
    // 不用省略值替代显式 null，也不从代表成员游标中读取额外路径。
    assert!(!allowed(json!({"op":"cachePage","scanId":"a-b-c","offset":0,"source":null})));
    assert!(!allowed(json!({"op":"cacheMembers","scanId":"a-b-c","cursor":{"offset":0,"id":"0","path":"/tmp"}})));
}

#[test]
fn packet_fields_preserve_named_objects_and_window_integer_precision() {
    // 只接受宿主生成的三段标识；合法但已过期的操作留给宿主判断。
    let allowed = |value: Value| Host::window_request(&value.to_string(), &value).is_some();
    for id in ["", "a-b", "a-b-", "a-B-c", "a-b-c-d", "123456789-a-b", "a-b-00000000000000000"] {
        assert!(!allowed(json!({"op":"cacheStatus", "operationId":id})));
        assert!(!allowed(json!({"op":"cacheCleanSafe", "scanId":id})));
        assert!(!allowed(json!({"op":"cacheCleanConfirm", "previewId":id, "confirmed":true})));
    }
    // 窗口的数字不能超过 JS 安全整数，嵌套游标和普通分页采用同一上限。
    let overflow = 1_u64 << 53;
    for (offset, valid) in [(overflow - 1, true), (overflow, false)] {
        assert_eq!(allowed(json!({"op":"cachePage","scanId":"a-b-c","offset":offset})), valid);
        assert_eq!(allowed(json!({"op":"cacheMembers","scanId":"a-b-c","cursor":{"offset":offset,"id":"0"}})), valid);
    }
    // 结构体的数组写法和枚举的对象写法都不是窗口允许的线上表示。
    assert!(!allowed(json!({"op":"cacheSavePolicy","policy":[true,1,0,false]})));
    assert!(!allowed(json!({"op":"cacheMembers","scanId":"a-b-c","cursor":["0",0]})));
    assert!(!allowed(json!({"op":"cacheSummary","scanId":"a-b-c","source":{"logs":null}})));
}

#[test]
fn summary_counts_sources_once_and_does_not_invent_capacity() {
    // 计量来源从生产枚举生成，分类数量和顺序只在一处维护。
    let sources = SOURCES.map(|s| json!({"source":s}));
    let mut summary = json!({"displayRows":51,"items":61,"sources":sources,"capacity":{"reasons":["Unknown","Partial"]}});
    assert!(check("cacheSummary", &summary));
    for count in [json!(62), json!(0), json!(1.5), json!("51"), Value::Null] {
        summary["displayRows"] = count;
        assert!(!check("cacheSummary", &summary));
    }
    summary["displayRows"] = json!(51);
    summary["capacity"]["reasons"] = json!(["NoSuchCategory"]);
    assert!(!check("cacheSummary", &summary));
    summary["capacity"]["reasons"] = json!([]);
    summary["sources"] = json!(vec![json!({"source":"download"}); 5]);
    assert!(!check("cacheSummary", &summary));
}

#[test]
fn pages_match_source_and_representative_counts() {
    // 日志行只应出现在显式授权的分类下。
    let mut request = json!({"op":"cachePage","offset":0});
    let mut page = json!({"items":[{"source":"logs","state":"Safe","count":1}],"next":null});
    assert!(!Host::window_reply(&request, &page));
    request["source"] = json!("logs");
    assert!(Host::window_reply(&request, &page));
    page["items"][0]["source"] = Value::Null;
    assert!(!Host::window_reply(&request, &page));
    // 合并行必须准确报告一个或多个文件，游标不能引用丢失精度的个数。
    page["items"][0]["source"] = json!("logs");
    for count in [json!(0), json!(-1), json!("11"), json!(1.5), json!(1_u64 << 53)] {
        page["items"][0]["count"] = count;
        assert!(!Host::window_reply(&request, &page));
    }
}

#[test]
fn page_cursor_advances_by_a_whole_page_only() {
    let row = json!({"source":"proton","outcome":"skipped","state":"Unknown","count":1});
    // 从非零偏移读取整页才能区分相对页长与绝对游标。
    for operation in ["cacheCleanPage", "cachePage", "cacheMembers"] {
        let request =
            if operation == "cacheMembers" { json!({"op":operation,"cursor":{"offset":50}}) } else { json!({"op":operation,"offset":50}) };
        for (size, next, valid) in [(50, 100, true), (50, 51, false), (50, 50, false), (1, 51, false), (51, 101, false)] {
            let page = json!({"items":vec![row.clone();size],"next":next});
            assert_eq!(Host::window_reply(&request, &page), valid);
        }
    }
    let invalid = json!({"items":[{"source":"proton","outcome":"unknown"}],"next":null});
    assert!(!check("cacheCleanPage", &invalid));
}

#[test]
fn automatic_cleanup_has_one_active_operation_and_a_final_scan() {
    let mut value = json!({"phase":"complete","scanId":"a-b-c","operationId":"a-b-d","cleanId":null,"triggers":["startup","game_install"]});
    assert!(check("cacheAutoStatus", &value));
    for (field, replacement) in [("phase", json!("partial")), ("scanId", Value::Null), ("triggers", json!(["/tmp"]))] {
        let mut invalid = value.clone();
        invalid[field] = replacement;
        assert!(!check("cacheAutoStatus", &invalid));
    }
    // 正在清理时操作号和清理号必须相同。
    value["phase"] = json!("cleaning");
    value["cleanId"] = json!("a-b-c");
    assert!(!check("cacheAutoStatus", &value));
}

#[test]
fn status_details_are_aligned_with_the_original_errors() {
    // 故障说明可以为空，但更换数量会使问题与定位信息错位。
    let mut result = json!({"phase":"complete","total":3,"processed":3,"issues":["file","task"],"issueDetails":[null,{}]});
    assert!(check("cacheCleanStatus", &result));
    result["processed"] = json!(4);
    assert!(!check("cacheCleanStatus", &result));
    result["processed"] = json!(3);
    result["issueDetails"] = json!([null]);
    assert!(!check("cacheCleanStatus", &result));
}

#[test]
fn preview_and_saved_policy_never_imply_a_larger_selection() {
    let value = json!({"items":96,"files":96,"projects":1,"retainedItems":97});
    assert!(!check("cachePreview", &value));
    // 部分损坏的设置可以打开并修复，保存时必须返回持久化的结果。
    let draft = json!({"active":null,"activeIssue":"error","saved":null,"savedIssue":"error","defaults":{}});
    assert!(check("cachePolicy", &draft));
    assert!(!check("cacheSavePolicy", &draft));
}
