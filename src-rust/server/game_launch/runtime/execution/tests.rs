//! 仅生成命令和诊断，不调用脚本、注册表工具或真实游戏。
use super::*;
use crate::server::game_launch::runtime::windows;
use std::os::unix::fs::symlink;

fn input() -> io::Result<Value> {
    let mut input = json!({
        "pre":"/scripts/before launch", "bridge":true,
        "files":{"executable":"/game/entry.exe"},
        "proton":{"component":"proton","entry":["/private tool/proton","waitforexitandrun"],"windows":"11","registry":"/settings/current.reg"}
    });
    // 与正式计划使用同一套 Windows 命令生成器。
    input["proton"]["registryCommands"] = windows::registry(&Value::Null, &input)?;
    Ok(input)
}

#[test]
fn scripts_and_registry_share_frozen_runtime_order() -> io::Result<()> {
    let mut input = input()?;
    let steps = inspect("execution-plan", &input)?;
    assert_eq!(steps[0]["command"], json!(["/scripts/before launch"]));
    assert!(steps[0]["env"].is_null());
    // DX11 准备成功后才可以接触 Prefix 或运行注册表工具。
    assert_eq!(steps[1]["action"], "ready");
    assert_eq!(steps[2]["action"], "prefix");
    // 仅注册表带日志覆盖。用户路径包含空格，不能经 shell 拆词。
    for (index, failure) in [(3, "import"), (4, "version")] {
        assert_eq!(steps[index]["failure"], failure);
        assert_eq!(steps[index]["env"], json!({"PROTON_LOG":"0"}));
        assert_eq!(steps[index]["command"][0], "/private tool/proton");
        assert_eq!(steps[index]["command"][1], "waitforexitandrun");
    }
    input["dx12"] = json!(true);
    input["proton"]["umu"] = json!("/tool/umu-run");
    input["proton"]["entry"] = json!(["/tool/umu-run"]);
    let umu = inspect("execution-plan", &input)?;
    // 交给 UMU 的命令无需直启链接，也没有 DX11 的会话握手。
    assert_eq!(umu.as_array().unwrap().len(), 3);
    assert_eq!(umu[1]["command"][0], "/tool/umu-run");
    assert_eq!(umu[1]["command"][2], "import");
    assert_eq!(umu[2]["command"][2], "add");
    Ok(())
}

#[test]
fn native_recheck_precedes_game_and_cleanup_depends_on_scope() -> io::Result<()> {
    let input = json!({"importRoot":"/media/external","pre":"/bin/before","post":"/bin/after"});
    let steps = inspect("execution-plan", &input)?;
    assert_eq!(steps[0]["stage"], "pre_script");
    assert_eq!(steps[1]["action"], "files");
    // 后置命令不得提前出现在组内准备计划中。
    assert_eq!(steps.as_array().unwrap().len(), 2);
    assert_eq!(inspect("execution-cleanup", &input)?, json!([]));
    let cleanup = inspect("execution-cleanup", &json!({"cleanup":true,"post":"/bin/after"}))?;
    assert_eq!(cleanup[0]["stage"], "post_script");
    assert_eq!(cleanup[0]["command"], json!(["/bin/after"]));
    Ok(())
}

#[test]
fn rejects_arbitrary_command_or_text_and_unrecognized_operation() -> io::Result<()> {
    let mut input = input()?;
    // 变更已登记的注册表工具不能变相执行另一个 Windows 程序。
    let mut wrong_program = input.clone();
    wrong_program["proton"]["entry"][0] = json!("/private tool/another-tool");
    assert!(inspect("execution-plan", &wrong_program).is_err());
    let mut wrong_argument = input.clone();
    wrong_argument["proton"]["entry"][1] = json!("other-argument");
    assert!(inspect("execution-plan", &wrong_argument).is_err());
    input["proton"]["registryCommands"][0][0] = json!("game.exe");
    assert!(inspect("execution-plan", &input).is_err());
    assert!(inspect("execution-plan", &json!({"pre":["/bin/sh","-c"]})).is_err());
    // 退出码不允许附带原始 stderr、路径或伪造的下一条诊断。
    let bad = json!({"failure":"payload","status":"42\nprivate output"});
    let error = inspect("execution-failure", &bad).unwrap_err();
    assert!(!error.to_string().contains("private"));
    assert!(inspect("execution-run", &Value::Null).is_err());
    Ok(())
}

#[test]
fn prefix_requires_same_directory_and_never_writes() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("pfx");
    let meta = fs::metadata(root.path())?;
    let mut input = json!({"prefix":root.path(),"inode":meta.ino().to_string(),"device":meta.dev().to_string()});
    // 即使确实缺少链接，查询也只能报告需要创建。
    assert_eq!(inspect("execution-prefix", &input)?, true);
    assert!(!file.try_exists()?);
    fs::create_dir(&file)?;
    assert_eq!(inspect("execution-prefix", &input)?, false);
    // 受管 C 盘入口不能被平行 pfx 子目录重定向。
    input["entryInPrefix"] = json!(true);
    assert!(inspect("execution-prefix", &input).is_err());
    fs::remove_dir(&file)?;
    symlink(".", &file)?;
    assert_eq!(inspect("execution-prefix", &input)?, false);
    fs::remove_file(&file)?;
    symlink("..", &file)?;
    assert!(inspect("execution-prefix", &input).is_err());
    fs::remove_file(&file)?;
    // 双方持有的目录不同即拒绝签发创建许可。
    input["inode"] = json!("0");
    assert!(inspect("execution-prefix", &input).is_err());
    assert!(!file.try_exists()?);
    Ok(())
}

#[test]
fn failure_preserves_exit_status_and_phase() -> io::Result<()> {
    let state = "SIGTERM · 权限不足";
    for (kind, expected) in
        [("pre_script", "启动前脚本失败"), ("post_script", "启动后脚本失败"), ("version", "Windows 版本"), ("import", "导入游戏注册表文件")]
    {
        let message = inspect("execution-failure", &json!({"failure":kind,"status":state}))?;
        let text = message.as_str().unwrap();
        assert!(text.contains(expected) && text.contains(state));
    }
    // spawn 失败时尚无进程退出状态。
    let spawn = inspect("execution-failure", &json!({"failure":"spawn"}))?;
    assert!(spawn.as_str().unwrap().contains("执行权限"));
    Ok(())
}

#[test]
fn payload_attribution_requires_umu_evidence_and_distinguishes_bridge_versions() -> io::Result<()> {
    let mut input = json!({"failure":"payload","status":53,"umuImportFailed":true});
    assert_eq!(inspect("execution-failure", &input)?, "游戏启动命令非正常退出（53）。");
    // 同一退出码下，发行方启动链优先于通用 Bridge 诊断。
    for (bridge, expected) in [
        (json!({"schemaVersion":3}), "DX11 配置"),
        (json!({"schemaVersion":2}), "DX12 3DMigoto"),
        (json!({"publisherBody":true,"schemaVersion":2}), "官方启动链失败"),
    ] {
        input["bridge"] = bridge;
        let message = inspect("execution-failure", &input)?;
        assert!(message.as_str().unwrap().contains(expected));
    }
    input["umu"] = json!(true);
    // 同时观察到 UMU 和失败证据时，依赖错误应优先于官方启动链接口诊断。
    let umu = inspect("execution-failure", &input)?;
    assert!(umu.as_str().unwrap().contains("兼容层加载依赖 DLL 失败（53）"));
    input["umuImportFailed"] = json!(false);
    let regular = inspect("execution-failure", &input)?;
    assert!(regular.as_str().unwrap().contains("官方启动链失败"));
    Ok(())
}
