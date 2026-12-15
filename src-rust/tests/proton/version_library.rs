//! 用隔离的开发工作树验证新增公开标识和原有安装登记始终指向同一物理库。

use super::{app, fixture, json, seed_resource_index};
use serde_json::{Value, json};
use std::{
    fs::{self, File, Permissions},
    io::{self, BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
};
use tempfile::tempdir;

const LIBRARY: &str = r#"
[[libraries]]
id = "runnable-tool"
label = "示例工具"
navigation = "settings.navigation.runtime"
storage = "proton"
actions = ["local", "import", "forget"]

[[libraries]]
id = "side-library"
label = "独立运行库"
navigation = "settings.navigation.graphics"
storage = "dxvk"
actions = ["local", "remove"]
"#;

fn version_declaration(path: &Path, metadata: &str) -> io::Result<()> {
    // 别名覆盖实际随包的安装声明，让用例同时经过版本目录和运行库校验。
    let layout = include_str!("../../../resource/Runtime/components/library.toml").parse::<toml::Table>().map_err(io::Error::other)?;
    let mut aliases = metadata.parse::<toml::Table>().map_err(io::Error::other)?;
    aliases.insert("version".into(), toml::Value::Integer(1));
    let libraries = layout["libraries"].as_array().expect("随包组件列表");
    let entries = aliases.get_mut("libraries").and_then(toml::Value::as_array_mut).expect("测试组件列表");
    for entry in entries {
        let alias = entry.as_table_mut().expect("测试组件表");
        let storage = alias["storage"].as_str().expect("持久组件标识");
        let driver = libraries.iter().find(|item| item["storage"].as_str() == Some(storage)).expect("存在已声明组件");
        let mut installation = driver.as_table().expect("组件安装声明").clone();
        // 公共操作由当前用例提供，安装向导不会隐式继承。
        installation.retain(|field, _| field != "setup");
        installation.extend(std::mem::take(alias));
        *alias = installation;
    }
    fixture(path, &toml::to_string(&aliases).map_err(io::Error::other)?)
}

fn command(home: &Path, resources: &Path, name: &str) -> Command {
    // 复用开发主窗口的环境约定，保证测试不会从编译源码里的资源表兜底。
    let mut command = app(home, resources.parent().unwrap(), name);
    command.env("SSMT4_DESKTOP_PORT", "4200").env("SSMT4_WORKTREE_RESOURCES", resources);
    command
}

fn enqueue_denied(home: &Path, resources: &Path) -> io::Result<()> {
    let mut host = command(home, resources, "download-center-host").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let output = host.stdout.take().ok_or_else(|| io::Error::other("缺少下载宿主回执"))?;
    let mut line = String::new();
    let checks = BufReader::new(output).read_line(&mut line).and_then(|_| assert_enqueue_denied(&line));
    // 关闭 stdin 通知原生队列退出，哪条断言失败都不会留下下载宿主或套接字。
    drop(host.stdin.take());
    let status = host.wait()?;
    assert!(status.success());
    checks
}

fn assert_enqueue_denied(hello: &str) -> io::Result<()> {
    let hello: Value = serde_json::from_str(hello)?;
    let socket = hello["socket"].as_str().ok_or_else(|| io::Error::other("缺少下载通道路径"))?;
    // 按真正的窗口信封发送有效标识。旧持久类别和禁用安装的公共标识都必须拒绝。
    for (kind, error) in [("proton", "未声明组件"), ("runnable-tool", "未启用 示例工具")] {
        let mut stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let request = json!({"window":"downloads", "request":{"op":"enqueue", "kind":kind, "releaseId":"demo.1"}});
        writeln!(stream, "{request}")?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply)?;
        let result: Value = serde_json::from_str(&reply)?;
        assert!(result["error"].as_str().is_some_and(|message| message.contains(error)), "{result}");
    }
    Ok(())
}

#[test]
fn renamed_component_reuses_the_old_registry_and_authorizes_every_operation() -> io::Result<()> {
    let home = tempdir()?;
    let project = tempdir()?;
    let resources = project.path().join("resource");
    seed_resource_index(project.path())?;
    let root = resources.join("Runtime");
    let definition = root.join("components/catalog.toml");
    fs::create_dir_all(definition.parent().unwrap())?;
    fixture(&root.join("sources.toml"), "[modules]\ncomponentLibraries = 'components/catalog.toml'\n")?;
    version_declaration(&definition, LIBRARY)?;
    json(command(home.path(), &resources, "storage-bootstrap").output()?)?;
    // 从旧入口写入登记后，新入口必须读取并操作同一份数据。
    let old_tool = home.path().join("old-tool");
    fs::create_dir_all(&old_tool)?;
    fixture(&old_tool.join("proton"), "#!/bin/sh\n")?;
    fs::set_permissions(old_tool.join("proton"), Permissions::from_mode(0o700))?;
    let selected = old_tool.to_str().unwrap();
    let old = command(home.path(), &resources, "ui-proton").args(["import", selected]).output()?;
    assert_eq!(json(old)?["added"], true);
    let run = |args: &[&str]| command(home.path(), &resources, "ui-versions").args(args).output();
    assert_catalog(&run)?;
    // 从下载协议验证同一套声明权限，防止绕过窗口直接入队。
    enqueue_denied(home.path(), &resources)?;
    assert_access(selected, &run)?;
    assert_release_lock(project.path(), selected, &run)?;

    // 资源关闭导入后，旧登记仍可查看和忘记，且不会删除物理工具。
    version_declaration(&definition, &LIBRARY.replace("\"local\", \"import\", \"forget\"", "\"local\", \"forget\""))?;
    assert!(!run(&["runnable-tool", "can-import"])?.status.success());
    assert!(json(run(&["runnable-tool", "forget", selected])?)?.is_null());
    assert!(old_tool.join("proton").is_file());
    assert!(json(run(&["runnable-tool", "local"])?)?["versions"].as_array().unwrap().is_empty());

    assert_bad_declarations(&definition, &run)
}

fn assert_catalog(run: &impl Fn(&[&str]) -> io::Result<Output>) -> io::Result<()> {
    // 回执展示原生权限，安装目录和归档字段仍由宿主保管。
    let catalog = json(run(&["catalog"])?)?;
    assert_eq!(catalog[0]["id"], "runnable-tool");
    assert_eq!(catalog[0]["storage"], "proton");
    assert_eq!(catalog[0]["actions"], json!(["local", "import", "forget"]));
    let public = catalog[0].as_object().expect("公开组件表");
    assert!(!public.contains_key("directory"));
    Ok(())
}

// 页面公开身份和旧命令行身份共享收据，窗口权限则按公开操作核验。
fn assert_access(selected: &str, run: &impl Fn(&[&str]) -> io::Result<Output>) -> io::Result<()> {
    let local = json(run(&["runnable-tool", "local"])?)?;
    assert_eq!(local["versions"][0]["path"], selected);
    assert_eq!(local["versions"][0]["imported"], true);
    assert!(json(run(&["side-library", "local"])?)?["versions"].as_array().unwrap().is_empty());
    assert_eq!(json(run(&["runnable-tool", "can-import"])?)?, true);
    // 旧标识、另一物理库、未启用动作及相对路径都不能借目录登记绕过授权。
    for args in [
        &["proton", "local"][..],
        &["side-library", "can-import"],
        &["side-library", "forget", selected],
        &["runnable-tool", "remove", "old-tool"],
        &["runnable-tool", "import", "../other"],
    ] {
        assert!(!run(args)?.status.success(), "{args:?} should be rejected");
    }
    Ok(())
}

fn assert_release_lock(project: &Path, selected: &str, run: &impl Fn(&[&str]) -> io::Result<Output>) -> io::Result<()> {
    let lease = File::open(project.join(".SSMT4-Linux/Proton"))?;
    lease.lock()?;
    // 用独立进程争同一文件锁，比模拟两个 IPC Promise 更接近真实下载及窗口。
    let busy = run(&["runnable-tool", "forget", selected])?;
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("另一个 示例工具 操作正在进行"));
    // 另一物理类别继续读取自己的已提交状态。
    assert!(json(run(&["side-library", "local"])?)?["versions"].as_array().unwrap().is_empty());
    lease.unlock()?;

    Ok(())
}

fn assert_bad_declarations(definition: &Path, run: &impl Fn(&[&str]) -> io::Result<Output>) -> io::Result<()> {
    // 错误声明应明确失败，包括重复占用物理库、虚构导入能力和缺失远程清单权限。
    version_declaration(definition, &LIBRARY.replace("storage = \"dxvk\"", "storage = \"proton\""))?;
    assert!(!run(&["runnable-tool", "local"])?.status.success());
    version_declaration(definition, &LIBRARY.replace("[\"local\", \"remove\"]", "[\"local\", \"import\"]"))?;
    assert!(!run(&["side-library", "can-import"])?.status.success());
    version_declaration(definition, &LIBRARY.replace("[\"local\", \"remove\"]", "[\"local\", \"install\"]"))?;
    assert!(!run(&["catalog"])?.status.success());
    // 空声明无法区分已禁用全部库和分发出错，因此不接受。
    version_declaration(definition, "libraries = []\n")?;
    assert!(!run(&["catalog"])?.status.success());
    Ok(())
}
