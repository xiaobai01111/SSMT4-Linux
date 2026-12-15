//! 发布页权限、检测日志与页面报告来自同一轮实际比较。窗口不能用展示字段拼装外部地址。
use super::*;
use crate::logging::{Event, Level};

#[cfg(test)]
mod tests;

pub(super) fn reply(action: &str, report: Value) -> io::Result<Value> {
    // 仅已登记的原生日志管道持有操作编号。直接运行命令或编辑配置仍按原格式输出。
    let Some(id) = crate::server::window_operation_id().filter(|_| action != "edit") else { return Ok(report) };
    desktop(action, report, &id)
}

fn authorized(release: &Value) -> Option<String> {
    // 远端返回的原始标签、错误或比较结果未知，均不构成打开网页的许可。
    if release["status"] != "update" || !release["error"].is_null() {
        return None;
    }
    https(release["page"].as_str()?).ok().map(String::from)
}

fn annotate(sources: &mut [Value], id: &str) -> Vec<String> {
    let mut causes = Vec::new();
    for source in sources {
        let Some(text) = source["release"]["error"].as_str().filter(|s| !s.is_empty()) else { continue };
        // 来源分别保留原始原因，但同一轮检测的所有错误使用一个诊断编号。
        causes.push(text.to_owned());
        source["release"]["operationId"] = json!(id);
    }
    causes
}

fn failure(causes: &[String], id: &str) -> Event {
    let mut event = Event::new(Level::Error, ("version_check", "check_sources"), "程序版本来源检测失败");
    event.code = Some("VERSION_CHECK".into());
    event.cause = Some(causes.join(" · "));
    event.operation_id = Some(id.into());
    event
}

// 开发树需要显式预发布选项才联网，普通读取不会获得地址。
fn online(action: &str, report: &Value) -> bool {
    match action {
        "check" => report["worktree"] != true,
        "check-preview" => report["includePrereleases"] == true,
        _ => false,
    }
}

// 每个来源已按本次预发布选项完成比较。普通读取尚未检测，不占用推荐位置。
fn priority(release: &Value) -> Option<usize> {
    // 真实的来源错误比不支持当前渠道的镜像更有价值，需保留其诊断编号。
    const GROUPS: &[&[&str]] = &[
        &["update"],
        &["current", "local_newer", "unknown"],
        &["prerelease_only"],
        &["unavailable"],
        &["error"],
        &["preview_unsupported"],
    ];
    let status = release["status"].as_str().or_else(|| release["error"].as_str().map(|_| "error"))?;
    GROUPS.iter().position(|group| group.contains(&status))
}

// 启动和设置页共用推荐结果。同级保留配置中最先出现的来源，序号与授权表一一对应。
fn recommended_index(action: &str, sources: &[Value]) -> Option<usize> {
    if action == "read" {
        return None;
    }
    let ranked = sources.iter().enumerate().filter_map(|(index, source)| Some((priority(&source["release"])?, index)));
    ranked.min().map(|(_, index)| index)
}

fn desktop(action: &str, mut report: Value, id: &str) -> io::Result<Value> {
    let mut reply = json!({"pages":[]});
    let online = online(action, &report);
    let sources = report["sources"].as_array_mut().ok_or_else(|| io::Error::other("程序版本回执缺少发布来源"))?;
    if online {
        // 被拒绝的来源也占用原来的位置，不能让后面的成功来源顶替它。
        reply["pages"] = json!(sources.iter().map(|s| authorized(&s["release"])).collect::<Vec<_>>());
        let causes = annotate(sources, id);
        if causes.is_empty() {
            reply["log"] = json!(["INFO", "check_finished", format!("已检测 {} 个发布来源", sources.len())]);
        } else {
            reply["diagnostic"] = serde_json::to_value(failure(&causes, id))?;
        }
    } else if action == "check" {
        // 工作树默认只读本地 .version，不能把比较结果转换为联网授权。
        reply["log"] = json!(["INFO", "check_finished", "已比较工作树程序版本"]);
    }
    if let Some(index) = recommended_index(action, sources) {
        report["recommendedIndex"] = json!(index);
    }
    reply["report"] = report;
    Ok(reply)
}
