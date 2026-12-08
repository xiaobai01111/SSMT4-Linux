//! 损坏最新对象只影响可用性，不授权来自历史档案的恢复或重新登记。
use super::{Home, KIND, LOOPBACK, Result, Session, browser_home, digest, key, read_fixture, records, write_fixture};
use anyhow::Context;
use serde_json::{Value, json};
use std::path::PathBuf;

fn save_bookmark_versions(session: &Session<'_>, newer: &Value) -> Result {
    // 通过会话写者登记前后态，使历史对象具有真实的发布凭据。
    let older = records("older bookmarks");
    session.verify_start(&older)?;
    let id = session.hello["sessionId"].as_str().context("会话助手缺少本轮 ID")?;
    let prepare = json!({"role":"bookmarks","before":older["records"]["bookmarks"],"after":newer["records"]["bookmarks"]});
    let receipt = session.home.ok(&["ui-metadata", "browser-prepare", id, LOOPBACK], Some(&prepare))?;
    let receipt: Value = serde_json::from_slice(&receipt.stdout)?;
    assert!(receipt["change"].is_string());
    // 只有用 prepare 返回的 change ID 完成写入，才会登记新的可信头。
    let finish = json!({"role":"bookmarks","change":receipt["change"],"actual":newer["records"]["bookmarks"]});
    session.home.ok(&["ui-metadata", "browser-finish", id, LOOPBACK], Some(&finish))?;
    Ok(())
}

struct DamagedHead {
    head: (String, Option<String>, i64),
    earlier_path: PathBuf,
    earlier: Vec<u8>,
}

impl DamagedHead {
    fn damage(home: &Home, baseline: &Value, (kind, key): (&str, &str)) -> Result<Self> {
        assert_eq!(crate::business_db::row(baseline, kind, key)["state"], "consistent");
        let head = home.head_versions(kind, key)?;
        let object = |digest: &str| home.metadata().join("objects").join(digest);
        let old = head.1.as_deref().context("业务写入未保存上一代")?;
        assert_ne!(old, head.0);
        let earlier_path = object(old);
        let earlier = read_fixture(&earlier_path)?;
        // 先验证两代可读且摘要匹配，拒绝原因才只能来自随后损坏的对象。
        assert_eq!(digest(&earlier), old);
        assert_eq!(digest(&read_fixture(object(&head.0))?), head.0);
        write_fixture(object(&head.0), b"damaged latest")?;
        Ok(Self { head, earlier_path, earlier })
    }

    fn verify(self, home: &Home, (kind, key): (&str, &str)) -> Result {
        // 恢复被拒绝后，不能回退可信指针、清理坏头或改写仍完整的历史。
        assert_eq!(home.head_versions(kind, key)?, self.head);
        assert_eq!(read_fixture(home.metadata().join("objects").join(self.head.0))?, b"damaged latest");
        assert_eq!(read_fixture(self.earlier_path)?, self.earlier);
        Ok(())
    }
}

fn assert_no_directions(home: &Home, report: &Value, (kind, key): (&str, &str)) -> Result {
    let items = report["items"].as_array().with_context(|| format!("报告未列出待核对的项目: {report}"))?;
    let same_key = items.iter().filter(|row| row["kind"] == kind && row["key"] == key).collect::<Vec<_>>();
    // 只允许报告坏头，不能给同键生成额外可被选中的历史行。
    assert_eq!(same_key.len(), 1, "{report}");
    let row = same_key[0];
    assert_eq!(row["source"], "trusted");
    assert_eq!(row["state"], "unavailable");
    let previous = digest(&serde_json::to_vec(&(kind, key, "previous"))?);
    assert_eq!(row["actions"], json!([]));
    // 伪造历史 ID 与选择真实坏头分别验证服务端的两道拒绝。
    for (selection, reason) in [(json!(previous), "未知报告项"), (row["id"].clone(), "方向不可用")] {
        let request = json!({"reportId":report["reportId"],"items":[{"id":selection,"action":"restore"}]});
        let refused = home.run(&["ui-metadata", "plan"], Some(&request))?;
        let error = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success() && refused.stdout.is_empty() && error.contains(reason), "{error}");
    }
    Ok(())
}

#[test]
fn damaged_latest_does_not_authorize_previous_browser_and_migoto_objects() -> Result {
    let home = browser_home()?;
    let session = Session::normal(&home, LOOPBACK)?;
    let newer = records("newer bookmarks");
    save_bookmark_versions(&session, &newer)?;
    // 同一轮会话同时覆盖两个不允许使用旧头的业务域。
    for enabled in [true, false] {
        home.ok(&["ui-migoto", "save"], Some(&json!({"enabled":enabled})))?;
    }
    let baseline = session.observe("check", &newer)?;
    let browser_key = key(LOOPBACK);
    let domains = [(KIND, browser_key.as_str()), ("migoto_global", "1")];
    // 在同一报告里同时拒绝两项之前，保留各自索引代次与原件作为独立证据。
    let mut evidence = Vec::new();
    for domain in domains {
        evidence.push(DamagedHead::damage(&home, &baseline, domain)?);
    }
    let report = home.check()?;
    for domain in domains {
        assert_no_directions(&home, &report, domain)?;
    }
    assert_eq!(home.json(&["ui-metadata", "status"])?["pending"], false);
    assert_eq!(home.json(&["ui-migoto", "read"])?["enabled"], false);
    assert_eq!(home.check()?["items"], report["items"]);
    // 退出时没有封存回执，不能通过离线工作进程接着执行未获授权的恢复。
    session.finish(None)?;
    for (domain, evidence) in domains.into_iter().zip(evidence) {
        evidence.verify(&home, domain)?;
    }
    assert!(!home.0.path().join("browser-requests").exists());
    Ok(())
}
