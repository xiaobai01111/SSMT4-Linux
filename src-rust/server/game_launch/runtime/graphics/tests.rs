//! 用私有目录模拟两个 Proton 布局，不加载或执行任何 DLL。
use super::*;
use std::os::unix::fs::symlink;
use tempfile::tempdir;

fn put(file: &Path, content: &str) -> io::Result<()> {
    fs::create_dir_all(file.parent().expect("夹具目录"))?;
    fs::write(file, content)?;
    Ok(())
}

fn expect(file: &Path, expected: &str) -> io::Result<()> {
    let actual = fs::read_to_string(file)?;
    assert_eq!(actual, expected);
    Ok(())
}

// 模拟由安装服务解析过的前缀和兼容层目录，保持两者独立。
fn plan(root: &Path, layers: Value) -> io::Result<Value> {
    let prefix = root.join("prefix");
    fs::create_dir(&prefix)?;
    Ok(json!({"files":{"prefix":prefix,"proton":root.join("proton"),"graphics":layers},
        "proton":{"entry":["proton"],"executable":"proton"},"runtimeIndex":1,"command":["wrapper","proton"]}))
}

#[test]
fn disabled_layer_keeps_original_and_cleans_partial_tool() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    let relative = "files/lib/wine/vkd3d-proton/x86_64-windows";
    let original = root.join("proton").join(relative);
    // 停用标志来自真实的运行时选项。不能将缺少的 Wine 原件当作停用成功。
    let disabled = super::super::tools::graphics(&json!({"vkd3d":{"version":"disabled"}}), "vkd3d")?;
    let mut plan = plan(root, json!({"vkd3d":disabled}))?;
    let layer = Layer::parse("vkd3d")?;
    for dll in &layer.libraries.required {
        put(&original.join(dll), "translation")?;
    }
    let failed = prepare(&mut plan).unwrap_err();
    assert!(failed.to_string().contains("缺少用于关闭 VKD3D"));
    let entries = fs::read_dir(root.join("prefix"))?;
    assert_eq!(entries.count(), 0);
    // 旧 Wine 没有独立 Core，停用后两个槽位应使用同一份 Wine 原件。
    put(&root.join("proton/files/lib/wine/x86_64-windows/d3d12.dll"), "wine")?;
    layer.verify(&root.join("proton"), &disabled)?;
    let owner = prepare(&mut plan)?.expect("需要暂存");
    let staged = path(&plan["env"]["PROTONPATH"]).join(relative);
    // 只改包装器之后的入口，注册表的命令应与游戏一致。
    assert_eq!(plan["command"][0], "wrapper");
    assert_eq!(plan["command"][1], plan["proton"]["entry"][0]);
    assert_eq!(plan["command"][1], json!(owner.path().join("tool/proton")));
    for dll in &layer.libraries.required {
        expect(&staged.join(dll), "wine")?;
        expect(&original.join(dll), "translation")?;
    }
    // 会话退出后独占目录消失，原 Proton 仍在原位置。
    drop(owner);
    assert!(!staged.try_exists()?);
    Ok(())
}

#[test]
fn selected_dll_replaces_only_the_matching_private_entry() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    let source = root.join("x86");
    put(&source.join("x64/DXGI.DLL"), "selected")?;
    let mut plan = plan(root, json!({"dxvk":{"path":source}}))?;
    // 即使包根名叫 x86，也不能把 x64 子目录里的 DLL 用于 32 位 Wine。
    let tool = root.join("proton");
    let x64 = "dist/lib64/wine/dxvk/dxgi.dll";
    let x86 = "dist/lib/wine/dxvk/dxgi.dll";
    put(&tool.join(x86), "32")?;
    put(&tool.join("shared"), "bundled")?;
    fs::create_dir_all(tool.join("dist/lib64/wine/dxvk"))?;
    // 目标本身是链接时，替换必须先解除副本中的链接。
    symlink("../../../../shared", tool.join(x64))?;
    let _owner = prepare(&mut plan)?.expect("需要暂存");
    let staged = path(&plan["env"]["PROTONPATH"]);
    expect(&staged.join(x64), "selected")?;
    expect(&staged.join(x86), "32")?;
    expect(&staged.join("shared"), "bundled")?;
    expect(&tool.join(x64), "bundled")
}

#[test]
fn rejects_external_layer_directory_and_recursive_prefix() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    let tool = root.join("proton");
    let source = root.join("pkg");
    let outside = tempdir()?;
    let outside = outside.path();
    put(&source.join("x64/dxgi.dll"), "selected")?;
    put(&outside.join("dxgi.dll"), "original")?;
    let mut plan = plan(root, json!({"dxvk":{"path":source}}))?;
    // 不能跟随图形目录的绝对链接向外写入，即使它原本可读。
    fs::create_dir_all(tool.join("files/lib64/wine"))?;
    symlink(outside, tool.join("files/lib64/wine/dxvk"))?;
    let external = prepare(&mut plan).unwrap_err();
    assert!(external.to_string().contains("外部位置"));
    expect(&outside.join("dxgi.dll"), "original")?;
    // 嵌套前缀会让复制过程读到自己的输出，须在创建之前拒绝。
    plan["files"]["prefix"] = json!(tool.join("nested"));
    let recursive = prepare(&mut plan).unwrap_err();
    assert!(recursive.to_string().contains("前缀目录"));
    Ok(())
}

#[test]
fn fixture_uses_declared_architectures_files_and_roots() -> io::Result<()> {
    // 使用完全不同的目录、组件和文件名，确认布局解析不依赖系统上已安装的兼容层。
    let layout: Layout = serde_json::from_value(json!({"roots":["primary","secondary"],"shared":"both","base":"host",
        "x64":{"lib":"wide","aliases":["large","long"]},"x86":{"lib":"narrow","aliases":["short"]}}))?;
    let libraries: Libraries = serde_json::from_value(json!({"folder":"translation","required":["draw.dll"],"optional":[]}))?;
    layout.validate([&libraries].into_iter())?;
    let layer = Layer { layout: &layout, libraries: &libraries, label: "Sample" };
    let temp = tempdir()?;
    let tool = temp.path().join("compat");
    let dir = tool.join("primary/both/host/translation/large");
    let pkg = temp.path().join("package");
    put(&dir.join("draw.dll"), "builtin")?;
    put(&pkg.join("LONG/DRAW.dll"), "replacement")?;
    // 组件可依据额外别名匹配同一架构，但未声明停用动作时不允许请求恢复。
    let copies = layer.replacements(&tool, &json!({"path":pkg}))?;
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].target, dir.join("draw.dll"));
    assert_eq!(copies[0].source, pkg.join("LONG/DRAW.dll"));
    assert!(layer.replacements(&tool, &json!({"disabled":true})).is_err());
    Ok(())
}
