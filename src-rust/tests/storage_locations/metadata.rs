//! 固定库使用原布局之外的所有权规则。只在临时 HOME 和独立卷中换名或制造失效索引。
use super::{CONTROL, command, plan, reply, run, sample, seed};
use rusqlite::Connection;
use serde_json::Value;
use std::{fs, io, path::Path, process::Stdio};

// 故意移动整个目录而不是复制文件，让路径相同、inode 不同的场景可复现。
fn relocate(from: &Path, to: &Path) -> io::Result<()> {
    let moved = fs::rename(from, to);
    moved.map_err(|e| io::Error::new(e.kind(), format!("夹具换名 {} → {}：{e}", from.display(), to.display())))
}

// 走与设置窗口相同的 stdin 接口：动作只能引用本次检查实际返回的条目编号。
fn plan_recovery(home: &Path, report: &Value, item: &Value) -> io::Result<()> {
    let mut child =
        command(home).args(["ui-metadata", "plan"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    {
        let stdin = child.stdin.take().expect("stdin");
        serde_json::to_writer(
            stdin,
            &serde_json::json!({
                "reportId": report["reportId"],
                "items": [{"id": item["id"], "action": "restore"}]
            }),
        )?;
    }
    let result = child.wait_with_output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    Ok(())
}

// 同一份报告还可能包含别的域；不能按顺序把第一个问题当成布局问题。
fn layout_issue(report: &Value) -> &Value {
    report["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "layout" && item["key"] == "active")
        .expect("活动存储位置的校验项")
}

// 绕过展示层直接核对固定库头和对应对象，能发现路径正确但锚点没有推进的情况。
fn layout_head(root: &Path) -> Result<(i64, Value), Box<dyn std::error::Error>> {
    let fixed = root.join("Metadata");
    let db = Connection::open_with_flags(fixed.join("index.sqlite3"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (generation, digest): (i64, String) =
        db.query_row("SELECT generation,current FROM heads WHERE kind='layout' AND key='active'", [], |row| row.try_into())?;
    let value = serde_json::from_reader(fs::File::open(fixed.join("objects").join(digest))?)?;
    Ok((generation, value))
}

#[test]
fn rejects_foreign_fixed_metadata_and_reserved_destinations() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let fixed = root.join("Metadata");
    // 保留区约束对所有可选的布局根都生效，而不仅是数据根。
    let control = home.path().join(CONTROL);
    for reserved in [&fixed, &fixed.join("objects"), &control, &control.join("sessions")] {
        for field in ["data", "config"] {
            assert!(plan(home.path(), field, reserved).is_err());
        }
    }
    // 链接和真实目录分开验证：拒绝跟随链接并不等于识别陌生库。
    let backup = home.path().join("saved-metadata");
    // 先移开真正的恢复库，固定路径上的替代物才能代表用户目录。
    relocate(&fixed, &backup)?;
    let foreign = home.path().join("foreign-dir");
    fs::create_dir(&foreign)?;
    // 哨兵证明失败没有改写用户的同名目录。
    sample(foreign.join("kept"), "原件")?;
    std::os::unix::fs::symlink(&foreign, &fixed)?;
    let destination = home.path().join("new-data");
    fs::create_dir(&destination)?;
    plan(home.path(), "data", &destination)?;
    let failed = reply(home.path(), &["storage-bootstrap"])?;
    assert_eq!(failed["errorCode"], "STORAGE_METADATA_CONFLICT");
    assert_eq!(failed["active"]["data"].as_str(), root.to_str());
    assert_eq!(fs::read_link(&fixed)?, foreign);
    assert_eq!(fs::read_to_string(foreign.join("kept"))?, "原件");
    assert!(fs::read_dir(&destination)?.next().is_none());
    fs::remove_file(&fixed)?;
    relocate(&foreign, &fixed)?;
    let failed = reply(home.path(), &["storage-bootstrap"])?;
    assert_eq!(failed["errorCode"], "STORAGE_METADATA_CONFLICT");
    assert_eq!(failed["active"]["data"].as_str(), root.to_str());
    assert_eq!(fs::read_to_string(fixed.join("kept"))?, "原件");
    assert!(fs::read_dir(&destination)?.next().is_none());
    Ok(())
}

/// 保存选择与实际发布分属两个时刻，只有外部已经可见的变化才可成为恢复依据。
#[test]
fn only_published_layout_preferences_advance_the_recovery_head() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let (generation, implicit) = layout_head(&root)?;
    assert_eq!(implicit["formatVersion"], 1);
    assert_eq!(implicit["data"], Value::Null);
    // 显式指定当前目录与“继承默认”不是同一个偏好；无需移动文件也要更新世代。
    assert_eq!(plan(home.path(), "data", &root)?["pending"], false);
    let explicit = layout_head(&root)?;
    assert_eq!(explicit.0, generation + 1);
    assert_eq!(explicit.1["data"].as_str(), root.to_str());
    assert_eq!(explicit.1["dataIdentity"], implicit["dataIdentity"]);
    let new = home.path().join("new-data");
    fs::create_dir(&new)?;
    // 目的地还未发布，不能先把计划中的路径写入锚点。
    assert_eq!(plan(home.path(), "data", &new)?["pending"], true);
    assert_eq!(layout_head(&root)?, explicit);
    assert_eq!(reply(home.path(), &["storage-bootstrap"])?["pending"], false);
    let (published, value) = layout_head(&root)?;
    assert_eq!(published, explicit.0 + 1);
    assert_eq!(value["data"].as_str(), new.to_str());
    assert_ne!(value["dataIdentity"], explicit.1["dataIdentity"]);
    assert!(!value.as_object().unwrap().contains_key("pending"));
    Ok(())
}

/// 按同一份计划依次制造身份、会话与原件冲突，保证失败不会悄悄生成新的默认目录。
#[test]
fn restores_a_corrupt_layout_only_with_original_directories_and_exclusive_lease() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let data = home.path().join("external-data");
    let config = home.path().join("external-config");
    fs::create_dir(&data)?;
    fs::create_dir(&config)?;
    plan(home.path(), "data", &data)?;
    plan(home.path(), "config", &config)?;
    assert_eq!(reply(home.path(), &["storage-bootstrap"])?["error"], Value::Null);

    // 先生成可信布局锚点，只破坏可变索引，不能连同恢复依据一起破坏。
    let control = home.path().join(CONTROL);
    let index = control.join("locations.json");
    sample(&index, "{损坏索引")?;
    // 恢复时的路径字符串不变，仅替换它所指的真实目录。
    let parked = home.path().join("parked-config");
    relocate(&config, &parked)?;
    fs::create_dir(&config)?;
    let mismatched = reply(home.path(), &["ui-metadata", "check"])?;
    assert!(!layout_issue(&mismatched)["actions"].as_array().unwrap().contains(&Value::from("restore")));
    fs::remove_dir(&config)?;
    relocate(&parked, &config)?;

    // 原目录归位后重新出具报告，旧报告不能凭路径字符串授权恢复。
    let report = reply(home.path(), &["ui-metadata", "check"])?;
    let item = layout_issue(&report);
    assert!(item["actions"].as_array().unwrap().contains(&Value::from("restore")));
    plan_recovery(home.path(), &report, item)?;
    // 即使打印报告的进程已退出，另一进程的共享租约也足以阻止写回。
    let lease = fs::File::open(control.join("sessions"))?;
    lease.lock_shared()?;
    assert!(!run(home.path(), &["ui-metadata", "apply"])?.status.success());
    assert_eq!(fs::read_to_string(&index)?, "{损坏索引");
    drop(lease);

    // 失败后的重试仍绑定原检查看到的字节，不能覆盖后续的损坏版本。
    let raw = "{后来改动的损坏索引";
    sample(&index, raw)?;
    assert!(!run(home.path(), &["ui-metadata", "apply"])?.status.success());
    assert_eq!(fs::read_to_string(&index)?, raw);
    reply(home.path(), &["ui-metadata", "cancel"])?;
    // 清除已经失效的确认，再确认最后这一份损坏内容。
    let report = reply(home.path(), &["ui-metadata", "check"])?;
    plan_recovery(home.path(), &report, layout_issue(&report))?;
    assert_eq!(reply(home.path(), &["ui-metadata", "apply"])?["pending"], false);
    let active = reply(home.path(), &["ui-storage"])?;
    assert_eq!(active["active"]["data"].as_str(), data.to_str());
    assert_eq!(active["active"]["config"].as_str(), config.to_str());
    assert_eq!(reply(home.path(), &["ui-preferences"])?["language"], "en");
    let mut found_backup = false;
    // 备份须包含最后一次确认的原文，而不是第一次检查或解析后的 JSON。
    for entry in fs::read_dir(control)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("locations.before-recovery-") {
            assert_eq!(fs::read_to_string(entry.path().join("locations.json"))?, raw);
            found_backup = true;
        }
    }
    assert!(found_backup);
    assert!(!root.join("config").try_exists()?);

    // 缺失与损坏是不同状态：没有有效的当前布局可供用户采纳。
    fs::remove_file(&index)?;
    let report = reply(home.path(), &["ui-metadata", "check"])?;
    let item = layout_issue(&report);
    let actions = item["actions"].as_array().unwrap();
    assert!(actions.contains(&Value::from("restore")));
    assert!(!actions.contains(&Value::from("accept")));
    plan_recovery(home.path(), &report, item)?;
    assert_eq!(reply(home.path(), &["ui-metadata", "apply"])?["pending"], false);
    assert_eq!(reply(home.path(), &["ui-storage"])?["active"], active["active"]);
    assert!(!root.join("config").try_exists()?);
    Ok(())
}
