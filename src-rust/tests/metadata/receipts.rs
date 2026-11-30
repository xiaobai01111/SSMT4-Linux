//! 两卷之间退出时只可能看到前态、后态或第三值；唯有前两种能够自动结算凭据。
use super::{Home, Result, global, write_fixture};
use anyhow::Context;
use rusqlite::{Connection, params};
use std::{fs, os::unix::fs::PermissionsExt};

struct PreparedConfig {
    before: String,
    after: String,
}

#[derive(Clone, Copy, Debug)]
enum LiveConfig {
    Before,
    After,
    ThirdValue,
}

fn interrupted(h: &Home) -> Result<PreparedConfig> {
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "language", "en"])?;
    let before = fs::read_to_string(h.conf())?;
    h.json(&["ui-preferences", "language", "zh-CN"])?;
    let after = fs::read_to_string(h.conf())?;
    // 后态先由业务写者发布，夹具只操作索引以模拟最后一次回执丢失。
    // 用真实写者的两个规范对象构造“已 prepare，未 finish”的持久状态。
    let path = h.metadata().join("index.sqlite3");
    let mut db = Connection::open(&path).context("打开已初始化的回执夹具索引")?;
    let tx = db.transaction().context("开始构造中断的配置写入")?;
    // 凭据引用索引内的摘要，不直接存放可编辑的配置文本。
    let (old, new): (String, String) = tx
        .query_row("SELECT previous,current FROM heads WHERE kind='config-global' AND key='global'", [], |row| row.try_into())
        .context("读取真实保存形成的前后摘要")?;
    // 回到 prepare 时的可信头，保留两个已经发布的内容对象。
    let rewind_head = "UPDATE heads SET current=previous,previous=NULL,generation=generation-1
         WHERE kind='config-global' AND key='global'";
    let rewound = tx.execute(rewind_head, []).context("将全局配置可信头倒回 prepare 前")?;
    let add_receipt = "INSERT INTO receipts(id,kind,key,before,after) VALUES('interrupted','config-global','global',?,?)";
    let pending = tx.execute(add_receipt, params![old, new]).context("持久化尚未 finish 的凭据")?;
    assert_eq!((rewound, pending), (1, 1));
    let committed = tx.commit();
    committed.context("提交 prepare 中断夹具")?;
    Ok(PreparedConfig { before, after })
}

#[test]
fn interrupted_receipts_only_settle_matching_commits() -> Result {
    for state in [LiveConfig::Before, LiveConfig::After, LiveConfig::ThirdValue] {
        // 每个状态都从独立 HOME 起步，避免前一个启动先消费凭据。
        let h = Home::new()?;
        let prepared = interrupted(&h)?;
        let content: &str = match state {
            LiveConfig::Before => &prepared.before,
            LiveConfig::After => &prepared.after,
            LiveConfig::ThirdValue => "version=2\nlanguage=en\ntheme=dark\n",
        };
        let conflict = matches!(state, LiveConfig::ThirdValue);
        write_fixture(h.conf(), content)?;
        let startup = h.run(&[], None)?;
        assert_eq!(startup.status.success(), !conflict, "{state:?}: {}", String::from_utf8_lossy(&startup.stderr));
        // 即使可以自动结算，也只能调整可信头，不能重写活动原件。
        assert_eq!(fs::read_to_string(h.conf())?, content);
        let report = h.check()?;
        assert_eq!(global(&report)["state"], if conflict { "changed" } else { "consistent" }, "{state:?}");
        // 前态撤销、后态确认，均应消费凭据；第三值必须留供人工决策。
        let index = h.index()?;
        let active: i64 = index.query_row("SELECT count(*) FROM receipts", [], |row| row.get(0)).context("检查启动后剩余的中断凭据")?;
        assert_eq!(active, i64::from(conflict), "{state:?}");
    }
    Ok(())
}

#[test]
fn writable_parent_cannot_become_metadata_authority() -> Result {
    let h = Home::new()?;
    fs::create_dir_all(h.root())?;
    // 即使库未初始化，也不能在可被他人替换的底层目录写入可信数据。
    fs::set_permissions(h.root(), fs::Permissions::from_mode(0o777))?;
    h.reject(&[])?;
    assert!(!h.metadata().exists());
    // 命令失败且没有建库时，仍须允许只读入口展示故障。
    assert_eq!(h.check()?["mode"], "recovery");
    Ok(())
}

#[test]
fn losing_the_browser_does_not_change_a_native_restore_choice() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "language", "en"])?;
    let trusted = fs::read_to_string(h.conf())?;
    write_fixture(h.conf(), trusted.replace("language=en", "language=zh-CN"))?;
    // 手动校验时页面失联，独占发布时原生配置和可信头均未变。
    let r = h.json(&["ui-metadata", "check", "--browser-unavailable"])?;
    let pending = r["items"]
        .as_array()
        .expect("校验报告应包含浏览器失联条目")
        .iter()
        .find(|v| v["kind"] == "browser")
        .expect("失联时也应单独报告浏览器数据");
    assert_eq!(pending["state"], "runtime-pending");
    assert_eq!(pending["actions"], serde_json::json!([]));
    // 计划使用失联报告生成的原生条目 id，不能换成一次正常检查的 id。
    let plan = serde_json::json!({"reportId":r["reportId"],"items":[{"id":global(&r)["id"],"action":"restore"}]});
    h.ok(&["ui-metadata", "plan", "--browser-unavailable"], Some(&plan))?;
    h.json(&["ui-metadata", "apply"])?;
    // CLI 应发布原生选择；没有页面不会改变本次覆盖方向。
    assert_eq!(h.json(&["ui-preferences"])?["language"], "en");
    Ok(())
}
