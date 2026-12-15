//! 用独立助手复查普通恢复的持久阶段、实际业务值和最终回执。
use super::{Home, Result, Value, json, read_fixture, write_fixture};
use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use std::{fs, process::Command};

const IDS: [&str; 2] = ["alpha", "beta"];

fn document(id: &str, quality: &str) -> String {
    // 公开质量字段用于核对读回；保留私有字段以覆盖受限恢复。
    format!("version=2\ngame_id={id}\nquality={quality}\napi_token=private-fixture\n")
}

fn select(home: &Home, ids: &[&str]) -> Result<Value> {
    let report = home.check()?;
    // 每个行动使用既有可信项及当前报告的身份约束。
    let rows = report["items"].as_array().context("缺少活动配置结果")?;
    let mut selected = Vec::new();
    for id in ids {
        let row =
            rows.iter().find(|r| r["kind"] == "config-game" && r["key"] == *id && r["source"] == "trusted").context("缺少游戏配置")?;
        assert_eq!(row["state"], "changed");
        selected.push(json!({"id":row["id"], "action":"restore"}));
    }
    let response = home.ok(&["ui-metadata", "plan"], Some(&json!({"reportId":report["reportId"],"items":selected})))?;
    Ok(serde_json::from_slice(&response.stdout)?)
}

fn progress(report: &Value, phase: &str, expected: &[(&str, bool)]) {
    // 回执的阶段、待办标志、序号与结算时间必须一致，不能只看退出码。
    let progress = &report["planProgress"];
    let rows: Vec<_> = expected.iter().map(|(key, verified)| json!({"kind":"config-game","key":key,"verified":verified})).collect();
    assert_eq!(report["pending"], phase != "settled");
    assert_eq!(progress["scope"], "items");
    assert_eq!(progress["phase"], phase);
    assert_eq!(progress["items"], Value::Array(rows));
    assert_eq!(progress["settledAt"].is_u64(), phase == "settled");
}

#[test]
fn partial_readbacks_survive_check_and_restart_without_certifying_a_failed_settlement() -> Result {
    let home = Home::new()?;
    home.bind_roots()?;
    let games = home.root().join("config/games");
    fs::create_dir_all(&games)?;
    let path = |id| games.join(format!("{id}.conf"));
    // 先在活动布局建立两项可信版本，然后在同一位置制造外部变化。
    for id in IDS {
        write_fixture(path(id), document(id, "trusted"))?;
    }
    home.ok(&[], None)?;
    assert!(home.check()?["planProgress"].is_null());
    for id in IDS {
        write_fixture(path(id), document(id, "external"))?;
    }
    progress(&select(&home, &IDS)?, "queued", &[("alpha", false), ("beta", false)]);
    let index = Connection::open_with_flags(home.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // 停在第二项的新证据写入之前，验证原计划在部分发布后仍可辨认。
    index.execute_batch(
        "CREATE TRIGGER stop_second BEFORE UPDATE OF source ON steps WHEN OLD.key='beta' BEGIN SELECT RAISE(ABORT,'fixture'); END",
    )?;
    home.reject(&["ui-metadata", "apply"])?;
    let status = || home.json(&["ui-metadata", "status"]);
    let first = read_fixture(path("alpha"))?;
    // 每次根进程退出后直接读磁盘，不能仅取上一次助手响应中的业务值。
    assert_ne!(first, document("alpha", "external").as_bytes());
    let fields = super::config_document::parse(std::str::from_utf8(&first)?)?;
    assert_eq!(fields["quality"].as_str(), Some("trusted"));
    assert_eq!(read_fixture(path("beta"))?, document("beta", "external").as_bytes());
    progress(&status()?, "publishing", &[("alpha", true), ("beta", false)]);
    home.reject(&["ui-metadata", "cancel"])?;
    // 重新检查或取消都不能丢弃阶段与已完成的一项。
    progress(&home.check()?, "publishing", &[("alpha", true), ("beta", false)]);
    // 继续放行第二项，在结算移除步骤时再次压住真实事务。
    index.execute_batch(
        "DROP TRIGGER stop_second; CREATE TRIGGER stop_finish BEFORE DELETE ON steps BEGIN SELECT RAISE(ABORT,'fixture'); END",
    )?;
    home.reject(&["ui-metadata", "apply"])?;
    let checked = [("alpha", true), ("beta", true)];
    let second = read_fixture(path("beta"))?;
    // 即使最后一次清理事务失败，已发布的第二项也必须可读。
    let fields = super::config_document::parse(std::str::from_utf8(&second)?)?;
    assert_eq!(fields["quality"].as_str(), Some("trusted"));
    home.ok(&[], None)?;
    progress(&status()?, "settling", &checked);
    progress(&home.check()?, "settling", &checked);
    home.reject(&["ui-metadata", "cancel"])?;
    index.execute_batch("DROP TRIGGER stop_finish")?;
    // 解开事务后才允许签发成功回执，随后幂等重放不再发布文件。
    home.ok(&[], None)?;
    let receipt = status()?;
    progress(&receipt, "settled", &checked);
    assert_eq!(home.json(&["ui-metadata", "apply"])?["planProgress"], receipt["planProgress"]);
    assert_eq!(read_fixture(path("alpha"))?, first);
    assert_eq!(read_fixture(path("beta"))?, second);
    // 新计划可以在尚未写入时取消；上一批结算不能借新批次复活。
    write_fixture(path("alpha"), document("alpha", "another"))?;
    progress(&select(&home, &["alpha"])?, "queued", &[("alpha", false)]);
    let cancelled = home.json(&["ui-metadata", "cancel"])?;
    assert_eq!(cancelled["pending"], false);
    assert!(cancelled["planProgress"].is_null(), "取消不能签发或复活成功回执");
    assert_eq!(read_fixture(path("alpha"))?, document("alpha", "another").as_bytes());
    Ok(())
}

fn run_publication_boundaries(cross_mount: bool) -> Result {
    // 涉及真实挂载时重新进入私有命名空间；普通边界测试不需要挂载权限。
    let work = tempfile::tempdir()?;
    let mut command = if cross_mount {
        let mut command = Command::new("unshare");
        command.args(["--user", "--map-current-user", "--keep-caps", "--mount", "--propagation", "private", "--", "python3"]);
        command
    } else {
        Command::new("python3")
    };
    command
        .args(["-E", "-s", "-B", concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures"), "support.plan_progress"])
        .arg(work.path())
        .arg(env!("CARGO_BIN_EXE_ssmt4-linux"));
    if cross_mount {
        // 子进程要核对自己的命名空间已与父级不同。
        command.arg(fs::read_link("/proc/self/ns/mnt")?);
    }
    let output = command.output()?;
    assert!(output.status.success(), "{}: {}", output.status, String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[test]
fn killed_mixed_plan_reopens_at_its_original_durable_boundaries() -> Result {
    run_publication_boundaries(false)
}

#[test]
#[ignore = "需以非 root 用户显式运行，内核须允许私有用户和挂载命名空间"]
fn cross_mount_readback_failures_keep_the_original_mixed_plan() -> Result {
    run_publication_boundaries(true)
}
