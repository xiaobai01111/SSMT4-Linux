//! 兼容组件来源可以各自失败。旧版目录保留可用项，诊断只关联本次返回错误的来源。
use super::{catalog::valid_id, model::Family};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Write},
};

// 操作只随窗口回执发送，不写进跨重启复用的发行缓存。目录故障仍允许浏览上一次的标签。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowFamily<'a> {
    #[serde(flatten)]
    family: &'a Family,
    release_actions: BTreeMap<&'a str, &'static str>,
}

fn project(family: &Family) -> WindowFamily<'_> {
    // 活动清单已经按来源策略重算可安装性。无效的附件编号不能成为新的安装请求。
    let available = family.installable && family.error.is_none();
    let release_actions = family
        .versions
        .iter()
        .map(|item| {
            let action = if available && valid_id(&item.id) { "install" } else { "blocked" };
            (item.id.as_str(), action)
        })
        .collect();
    WindowFamily { family, release_actions }
}

fn receipt(families: &[Family]) -> Value {
    let mut references = Vec::new();
    let mut causes = Vec::new();
    // 序号按完整清单计数，不能先过滤失败项再编号。
    for (index, family) in families.iter().enumerate() {
        let Some(cause) = family.error.as_deref().filter(|s| !s.is_empty()) else { continue };
        references.push(index);
        causes.push(cause);
    }
    // 窗口写者可复用上一次相同故障的编号，诊断交付后才能关联实际编号。
    let diagnostic = (!causes.is_empty()).then(|| json!({"error": causes.join(" · ")}));
    let value = families.iter().map(project).collect::<Vec<_>>();
    json!({"value":value, "diagnostic":diagnostic, "references":references})
}

pub(super) fn remote(families: Vec<Family>, out: impl Write) -> io::Result<()> {
    if crate::server::window_operation_id().is_some() {
        serde_json::to_writer(out, &receipt(&families))?;
    } else {
        // 现有 CLI 消费方继续直接遍历版本家族。
        serde_json::to_writer(out, &families)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn family(id: &str, error: Option<&str>) -> Family {
        Family {
            name: id.into(),
            id: id.into(),
            installable: true,
            error: error.map(str::to_owned),
            versions: Vec::new(),
            fetched_at: Some(42),
        }
    }

    #[test]
    fn only_failed_families_get_a_reference() {
        let online = family("ok", None);
        let offline = family("a", Some("离线"));
        let broken = family("b", Some("格式错误"));
        let reply = receipt(&[offline, online, broken]);
        // 故障可跨越原顺序中间的健康来源；上次成功时间仍可供页面展示。
        assert_eq!(reply["references"], json!([0, 2]));
        assert_eq!(reply["diagnostic"]["error"], "离线 · 格式错误");
        assert_eq!(reply["value"][0]["fetchedAt"], 42);
        assert_eq!(reply["value"][1]["id"], "ok");
        let healthy = receipt(&[family("ok", None)]);
        // 只有真实成功读取的新目录才能让窗口解除故障抑制。
        assert!(healthy["diagnostic"].is_null());
        assert_eq!(healthy["references"], json!([]));
    }

    #[test]
    fn release_actions_follow_the_active_source_policy() -> io::Result<()> {
        // 相同旧快照在有效来源、源码来源和离线回退中可见，只有有效来源可安装。
        let mut source = family("runtime", None);
        for id in ["runtime.1.2", "", "invalid/path"] {
            let row = json!({"id":id,"version":"v1","source":"runtime","arch":"x86_64","size":1});
            source.versions.push(serde_json::from_value(row)?);
        }
        let actions = |source: &Family| receipt(std::slice::from_ref(source))["value"][0]["releaseActions"].clone();
        assert_eq!(actions(&source), json!({"runtime.1.2":"install", "":"blocked", "invalid/path":"blocked"}));
        source.installable = false;
        assert_eq!(actions(&source)["runtime.1.2"], "blocked");
        source.installable = true;
        source.error = Some("来源离线".into());
        assert_eq!(actions(&source)["runtime.1.2"], "blocked");
        // 仅面向窗口的展示字段不会写回缓存或干扰命令行输出。
        let saved = serde_json::to_value(source)?;
        assert!(saved["releaseActions"].is_null());
        Ok(())
    }
}
