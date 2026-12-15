use super::*;
use anyhow::Context;
use serde_json::{Value, json};
use std::{fs::File, os::unix::fs::symlink};

fn layout(group: &str) -> Value {
    // 使用发布资源中没有的目录名，防止界面读配置而实际落盘仍用旧常量。
    json!({
        "mods": format!("Mod/{group}/Enabled"),
        "disabled": format!("Mod/{group}/Enabled/.Paused"),
        "shaders": format!("Mod/{group}/Effects"),
    })
}

fn parse(first: Value) -> io::Result<Workspaces> {
    // 即使只测试一组分量，也要把另一组带进来执行跨工作区冲突校验。
    let input = json!({"primary": first, "extra-2": layout("Second")});
    serde_json::from_value::<Workspaces>(input)?.checked()
}

#[test]
fn resource_names_drive_actual_directories_and_read_only_queries() -> anyhow::Result<()> {
    let dirs = parse(layout("First"))?;
    let temp = tempfile::tempdir().context("创建测试任务目录")?;
    let task = File::open(temp.path()).context("打开测试任务句柄")?;
    let primary = &dirs.0["primary"];
    assert!(primary.active(&task, false)?.is_none());
    assert!(!temp.path().join(ROOT).exists());
    // 准备一个工作区不能在另一个工作区里创建任何入口。
    let active = primary.active(&task, true)?.expect("active directory");
    super::super::layout::child(&active, primary.names()?.disabled, true)?.context("准备禁用仓")?;
    for path in ["Mod/First/Enabled", "Mod/First/Enabled/.Paused", "Mod/First/Effects"] {
        assert!(temp.path().join(path).is_dir());
    }
    assert!(!temp.path().join("Mod/Second").exists());
    // 即便声明合法，目录本身也可能在运行时被替换为指向其他任务的链接。
    let other = tempfile::tempdir().context("创建外部链接目标")?;
    symlink(other.path(), temp.path().join("Mod/Second")).context("替换另一个工作区的上级目录")?;
    assert!(dirs.0["extra-2"].active(&task, true).is_err());
    assert!(!other.path().join("Enabled").exists());
    Ok(())
}

#[test]
fn rejects_ambiguous_roots_and_conflicting_children() {
    // 解析成功但工作区越界时，错误应来自目录校验而不是后续磁盘访问。
    let rejected = |input| {
        let parsed = parse(input);
        let error = parsed.err().expect("invalid workspace");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    };
    // 安装登记只保留 Mod，不能借配置回到正文或宿主收据目录。
    for group in [".config", "..", "/abs", "First/Second", "NUL", "a\\b", "SECOND", "Second."] {
        rejected(layout(group));
    }
    // 单个字段脱离其他目录的共同父级也必须拒绝，不能逐项回退。
    for (field, path) in [
        ("mods", "Prefix/First/Enabled"),
        ("disabled", "Mod/Second/Enabled/.Paused"),
        ("disabled", "Mod/First/Enabled/visible"),
        ("disabled", "Mod/First/Enabled/.Paused/.extra"),
        ("shaders", "Mod/First/ENABLED"),
        ("shaders", "Mod/Second/Effects"),
        ("shaders", "/Mod/First/Effects"),
    ] {
        let mut bad = layout("First");
        bad[field] = json!(path);
        rejected(bad);
    }
}

#[test]
fn native_library_and_removed_packages_cannot_share_general_storage() -> io::Result<()> {
    // 基准目录是普通包和着色器所在分组中的独立分支。
    let dirs = parse(layout("First"))?;
    let layout = &dirs.0["primary"];
    layout.check_native("Mod/First/Native/Contents", "Removed")?;
    // 原生协议会创建与库同级的回收目录，校验时必须保护两个位置。
    for path in [
        "Prefix/First/Native/Contents",
        "Mod/Second/Native/Contents",
        "Mod/First/ENABLED/Contents",
        "Mod/First/effects/Contents",
        "Mod/First/Native/removed",
        "Mod/First/Native/../Contents",
    ] {
        assert!(layout.check_native(path, "Removed").is_err(), "{path}");
    }
    Ok(())
}

#[test]
fn dynamic_keys_reject_aliases_duplicates_and_invalid_queue_ids() -> anyhow::Result<()> {
    // 非内置标识可独立注册，显示元数据不影响目录分配。
    let mut value = layout("Third");
    value["title"] = json!("sample.title");
    value["renderer"] = json!("sample.renderer");
    value["order"] = json!(5);
    let entries = json!({"a_1": layout("First"), "b-2": layout("Second"), "third": value});
    let layouts = serde_json::from_value::<Workspaces>(entries)?.checked()?;
    assert_eq!(layouts.0["third"].mods, "Mod/Third/Enabled");
    // 在原始工作区文件上重复同一张合法的表，不能只解析最后一份目录。
    let one = toml::to_string(&json!({"a":value}))?;
    toml::from_str::<Workspaces>(&one)?.checked()?;
    assert!(toml::from_str::<Workspaces>(&format!("{one}\n{one}")).is_err());
    for key in ["bad:queue", "UPPER", "../", "constructor", "__proto__", &"x".repeat(97)] {
        assert!(serde_json::from_value::<Workspaces>(json!({(key):value})).is_err());
    }
    Ok(())
}
