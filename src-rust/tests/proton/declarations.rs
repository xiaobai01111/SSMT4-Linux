//! 用隔离资源树把新增 ID 经受管版本入口交给启动计划。

use super::{app, by_id};
use serde_json::{Value, json};
use std::{
    fs, io,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};
use tempfile::tempdir;

// 复制临时配置树；测试会改动索引但保留同一套未改的运行策略。
fn copy_into(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target)?;
    for file in fs::read_dir(source)? {
        let file = file?;
        let dest = target.join(file.file_name());
        if file.file_type()?.is_dir() {
            copy_into(&file.path(), &dest)?;
        } else {
            fs::copy(file.path(), dest)?;
        }
    }
    Ok(())
}

// 工具读取的是显式开发资源，且临时项目与 HOME 隔离。
fn select<'a>(command: &'a mut Command, resource: &Path) -> &'a mut Command {
    command.env("SSMT4_WORKTREE_RESOURCES", resource).env("SSMT4_DESKTOP_PORT", "9123")
}

// 测试只改临时路径，随包索引可以在其他用例中并行读取。
fn append(path: &Path, contents: &str) -> io::Result<()> {
    let mut declaration = fs::OpenOptions::new().append(true).open(path)?;
    declaration.write_all(contents.as_bytes())
}

fn declarations(resource: &Path) -> io::Result<()> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("resource/Runtime");
    let runtime = resource.join("Runtime");
    copy_into(&source, &runtime)?;
    // 图形层有与公开名称不同的持久身份，Windows 模式引用另一个可执行组件。
    // 安装类别独立声明，首选配置和资源选择仍走宿主的通用路径。
    append(
        &runtime.join("components/library.toml"),
        r#"
[[libraries]]
id = "sample-renderer"
storage = "sample-stack"
label = "Sample Graphical Stack"
navigation = "Sample"
actions = ["local", "remote", "install", "remove"]
directory = "SampleStack"
source = "SampleStack/sources.toml"
marker = ".ssmt4-example.toml"
archive = { type="windowsLibraries", files=["dxgi.dll"], architectures=[], legacyHeaders=[] }

[[libraries]]
id = "sample-compatibility"
storage = "sample-tool"
label = "Sample Compatibility Tool"
navigation = "Sample"
actions = ["local"]
directory = "SampleTool"
source = "SampleTool/sources.toml"
marker = ".ssmt4-sample-tool.toml"
archive = { type="executable", entry="sample-runner", required=["manifest"] }
legacyChoices = { custom = { label="Custom", directory=true } }
"#,
    )?;
    // 旧默认环境保留，新增策略独立选择同一 Windows 协议。
    let environments = runtime.join("games/runtime/environments.toml");
    let registry =
        fs::read_to_string(&environments)?.replace("modules = [\"environment\"]", "modules = [\"environment\", \"sample-environment\"]");
    fs::write(&environments, registry)?;
    append(
        &environments,
        r#"
[modes.sample-host]
protocol = "windows"
label = "Sample Execution"
component = "sample-tool"
launcher = "sample-host-tool"
"#,
    )?;
    append(&runtime.join("sources.toml"), "\nsample-environment = \"games/runtime/sample.toml\"\n")?;
    // 重新绑定组件与参数占位符，让查询生成实际选中的受管路径。
    let policy = runtime.join("games/runtime/environment.toml");
    let rules = fs::read_to_string(policy)?;
    let sample = rules
        .replace("id = \"dxvk\"\nplaceholder = \"DXVK_DIR\"", "id = \"sample-stack\"\nplaceholder = \"SAMPLE_DIR\"")
        .replace("component = \"dxvk\"", "component = \"sample-stack\"")
        .replace("\"/dxvk/", "\"/sample-stack/")
        .replace("\"dxvkConfig\"", "\"sampleStackConfig\"")
        .replace("loaderRequired = [\"dxvk\"", "loaderRequired = [\"sample-stack\"");
    fs::write(runtime.join("games/runtime/sample.toml"), sample)?;
    // 新组件偏好与其他运行档案字段使用同一标准模板。
    let template = runtime.join("games/runtime/defaults.toml");
    let text = fs::read_to_string(&template)?;
    let contents: toml::Value = toml::from_str(&text).map_err(io::Error::other)?;
    let mut table = contents.as_table().cloned().ok_or_else(|| io::Error::other("运行模板必须是表"))?;
    table.insert("sample-stack".into(), table["dxvk"].clone());
    fs::write(template, toml::to_string(&table).map_err(io::Error::other)?)?;
    Ok(())
}

fn publish_fixture(project: &Path) -> io::Result<()> {
    // 旧工作库的实际收据由现有迁移入口导入，测试没有直接伪造托管登记。
    let old = project.join(".SSMT4-Linux/sample-stack/example.1");
    fs::create_dir_all(&old)?;
    fs::write(old.join(".ssmt4-example.toml"), "id = 'example.1'\nversion = 'Version 1'\nfamily = 'Fixture'\n")?;
    // COFF 特征位足以验证 DLL 归档资格，文件无需在测试中加载。
    let mut dll = [0_u8; 88];
    dll[..2].copy_from_slice(b"MZ");
    dll[60] = 64;
    dll[64..68].copy_from_slice(b"PE\0\0");
    dll[87] = 0x20;
    let destination = old.join("dxgi.dll");
    let result = fs::write(&destination, dll);
    result.map_err(|error| io::Error::new(error.kind(), format!("写入 DLL 夹具 {}：{error}", destination.display())))
}

fn prepare(home: &Path, resource: &Path, settings: &Value) -> io::Result<Value> {
    let mut command = app(home, home, "game-runtime-query");
    // 用执行器的真实预检协议读取计划，测试无需启动 Windows 程序。
    let mut child = select(&mut command, resource).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    serde_json::to_writer(child.stdin.take().expect("已配置测试输入管道"), settings)?;
    let output = child.wait_with_output()?;
    super::json(output)
}

#[test]
fn declared_component_and_environment_reach_a_real_launch_plan() -> io::Result<()> {
    let temp = tempdir()?;
    let project = temp.path().join("project");
    let home = &temp.path().join("home");
    fs::create_dir(home)?;
    let resource = project.join("resource");
    declarations(&resource)?;
    super::seed_resource_index(&project)?;
    fs::create_dir_all(resource.join("Game"))?;
    let mut bootstrap = app(home, home, "storage-bootstrap");
    let output = select(&mut bootstrap, &resource).output()?;
    if !output.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    publish_fixture(&project)?;
    // 由公开版本库入口触发旧收据迁入，再按实际回执选定安装。
    let mut library = app(home, home, "ui-versions");
    let listed = super::json(select(&mut library, &resource).args(["sample-renderer", "local"]).output()?)?;
    let row = by_id(&listed, "example.1").ok_or_else(|| io::Error::other("新增组件未进入本机清单"))?;
    assert_eq!(row["managed"], true);
    assert_eq!(row["packageType"], "binary");
    // 已有命令行客户端按稳定标识发现同一发布登记，新类别无需添加子命令。
    let mut direct = app(home, home, "ui-sample-stack");
    let old_request = super::json(select(&mut direct, &resource).args(["local"]).output()?)?;
    assert_eq!(by_id(&old_request, "example.1"), Some(row));

    // 包装器由测试选择直接执行，使用本地工具而非系统兼容组件。
    let runtime = home.join("compatible");
    let prefix = home.join("prefix");
    let game = home.join("sample.exe");
    fs::create_dir(&runtime)?;
    fs::create_dir(&prefix)?;
    fs::write(&game, "")?;
    let exe = runtime.join("sample-runner");
    fs::write(&exe, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700))?;
    fs::write(runtime.join("manifest"), "")?;
    let request = json!({"op":"prepare","environmentModule":"sample-environment","inherited":{},
        "profile":{"runtime":{"mode":"sample-host", "proton":{"version":"custom","directory":runtime,"pressureVessel":false},
            "sample-stack":{"version":"local:example.1"}},
            "launch":{"executable":game,"prefix":prefix,"args":"${SAMPLE_DIR}/item ${UNKNOWN_DIR}"}}
    });
    // 普通环境变量样式文本仍保留原值，只展开策略声明过的目录。
    // 查询使用预检入口，断言来自目标游戏而非默认环境的实际命令。
    let plan = prepare(home, &resource, &request)?;
    let failure = plan.get("error");
    assert!(failure.is_none(), "{plan}");
    assert_eq!(plan["value"]["command"][0], json!(exe));
    assert_eq!(plan["value"]["command"][3], format!("{}/item", row["path"].as_str().expect("本机路径")));
    assert_eq!(plan["value"]["command"][4], "${UNKNOWN_DIR}");
    assert!(plan["value"]["files"]["graphics"]["sample-stack"]["path"].is_string());
    let steps = prepare(
        home,
        &resource,
        &json!({"op":"execution-plan","environmentModule":"sample-environment",
        "proton":plan["value"]["proton"]}),
    )?;
    // 注册表步骤消费同一冻结入口，不能回退成默认组件名称。
    assert_eq!(steps["value"][0]["action"], "prefix");
    assert_eq!(steps["value"][1]["command"][0], json!(exe));
    Ok(())
}
