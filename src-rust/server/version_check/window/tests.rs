//! 不访问网络。沿用发布源解析后的真实字段，验证从报告到窗口回执的权限收窄。
use super::*;

const ID: &str = "bd253b4d-fd7b-4458-a540-4752866efa26";
const PAGE: &str = "https://releases.example/ssmt4";

#[test]
fn errors_share_one_reference_without_changing_indexes() -> io::Result<()> {
    let report = json!({"sources":[
        {"release":{"error":"服务端拒绝"}},
        {"release":{"status":"current","page":PAGE}},
        {"release":{"status":"update","page":PAGE}},
        {"release":{"error":"镜像离线"}},
        {"release":{"status":"unavailable"}},
    ]});
    // 中间来源成功时，错误占位仍须保留，防止界面上的原始序号错位。
    let result = desktop("check", report, ID)?;
    assert_eq!(result["report"]["recommendedIndex"], 2);
    assert_eq!(result["pages"], json!([null, null, PAGE, null, null]));
    assert!(result["log"].is_null());
    // 失败事件保留未附加诊断号的原因，展现层收到的只有逐项结果。
    let event = &result["diagnostic"];
    assert_eq!(event["operationId"], ID);
    assert_eq!(event["event"], "check_sources");
    assert_eq!(event["cause"], "服务端拒绝 · 镜像离线");
    let sources = &result["report"]["sources"];
    assert_eq!(sources[0]["release"], json!({"error":"服务端拒绝","operationId":ID}));
    assert_eq!(sources[3]["release"], json!({"error":"镜像离线","operationId":ID}));
    assert!(sources[2]["release"]["operationId"].is_null());
    assert_eq!(sources[2]["release"]["status"], "update");
    Ok(())
}

#[test]
fn recommendations_use_the_first_update_and_keep_fallback_order() -> io::Result<()> {
    // 即使来源报告版本不同，同级结果也按来源顺序，不能改按标签排序。
    let mut sources = vec![json!({"name":"未检测"}), json!({"release":{"status":"preview_unsupported"}})];
    assert_eq!(recommended_index("check", &sources[..1]), None);
    // 依次追加更可信的检测结果，每一步都验证前一个退路已被替代。
    for release in [
        json!({"error":"离线"}),
        json!({"status":"unavailable"}),
        json!({"status":"prerelease_only"}),
        json!({"status":"current","tag":"v1.0.0"}),
        json!({"status":"update","tag":"v2.0.0","page":PAGE}),
    ] {
        sources.push(json!({"release":release}));
        assert_eq!(recommended_index("check", &sources), Some(sources.len() - 1));
    }
    sources.push(json!({"release":{"status":"update","tag":"v3.0.0","page":PAGE}}));
    // 允许预发布只影响单个来源的候选范围，不改变各来源之间的优先级。
    for action in ["check", "check-preview"] {
        let reply = desktop(action, json!({"sources":sources, "includePrereleases":action=="check-preview"}), ID)?;
        assert_eq!(reply["report"]["recommendedIndex"], 6);
        assert_eq!(reply["pages"][6], PAGE);
        assert_eq!(reply["report"]["sources"][6]["release"]["tag"], "v2.0.0");
    }
    Ok(())
}

#[test]
fn reading_and_offline_comparison_never_authorize_pages() -> io::Result<()> {
    let mut report = json!({"worktree":true,"sources":[{"release":{"status":"update","page":PAGE,"prerelease":true}}]});
    let check = desktop("check", report.clone(), ID)?;
    assert_eq!(check["report"]["recommendedIndex"], 0);
    assert_eq!(check["pages"], json!([]));
    assert_eq!(check["log"], json!(["INFO", "check_finished", "已比较工作树程序版本"]));
    // 仅有请求意图不足以开放地址，回执还须确认进行了在线检查。
    assert_eq!(desktop("check-preview", report.clone(), ID)?["pages"], json!([]));
    // 同一份报告仅执行读取时也不能保留先前窗口的授权。
    report["includePrereleases"] = json!(true);
    let read = desktop("read", report.clone(), ID)?;
    assert_eq!(read, json!({"pages":[],"report":report}));
    let online = desktop("check-preview", report, ID)?;
    assert_eq!(online["pages"], json!([PAGE]));
    assert_eq!(online["log"], json!(["INFO", "check_finished", "已检测 1 个发布来源"]));
    Ok(())
}

#[test]
fn empty_or_untrusted_results_are_not_updates() -> io::Result<()> {
    // 只接受来源配置允许的无凭据 HTTPS 页面，其他状态下的页面仍可展示但不可打开。
    for page in ["file:///tmp/page", "https://user@example.org/page", "http://example.org/page", ""] {
        assert_eq!(authorized(&json!({"status":"update","page":page})), None);
    }
    for status in ["unavailable", "prerelease_only", "preview_unsupported", "unknown", "local_newer", "current"] {
        let report = json!({"sources":[{"release":{"status":status,"page":PAGE}}]});
        let result = desktop("check", report, ID)?;
        assert_eq!(result["pages"], json!([null]));
        assert_eq!(result["log"][0], "INFO");
        assert!(result["diagnostic"].is_null());
    }
    // 缺少来源字段是协议错误；合法空清单仍有一次完整的检测记录。
    assert!(desktop("check", json!({}), ID).is_err());
    assert_eq!(desktop("check", json!({"sources":[]}), ID)?["log"][2], "已检测 0 个发布来源");
    Ok(())
}
