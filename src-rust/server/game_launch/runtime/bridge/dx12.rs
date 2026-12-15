//! 校验 DX12 正文、会话槽位和直启参数。文件身份作为挂载前复核的依据。
use super::*;

// 发行方链没有已验证的 DX12 透传协议，不能擅自改成直接启动。
pub(super) fn route(target: &Value) -> io::Result<()> {
    if !target.is_object() {
        return Err(error("DX12 3DMigoto 需要已登记的 Windows 本体。"));
    }
    if target["entry"].as_str().is_some_and(|s| s.starts_with("C:/")) || super::super::mod_bridge::is_publisher_route(target) {
        return Err(error("当前发行方启动链没有已验证的 DX12 本体参数传递方式。"));
    }
    Ok(())
}

// 不同运行协议占据的文件名不同，不能让未选择的工具阻止启动。
fn check_slots(body: &Path, mode: MigotoMode) -> io::Result<()> {
    let slots = &mode.definition().slots;
    // 按 Wine 的大小写规则检查目录项本身，包括没有目标的符号链接。
    for item in fs::read_dir(body)? {
        let name = item?.file_name();
        if slots.iter().any(|slot| name.eq_ignore_ascii_case(slot)) {
            return Err(error(&format!("已登记游戏入口旁存在 {}，DX12 会话不会覆盖该文件或目录。", name.to_string_lossy())));
        }
    }
    Ok(())
}

// 先检查原始相对路径，路径规范化会丢失空段和上级目录标记。
fn valid_app(entry: &str, app: &Path, files: &Value) -> bool {
    let relative = entry.split('/').all(|s| !matches!(s, "" | "." | ".."));
    relative
        && !dos_invalid(app)
        && exe(app)
        && app == path(&files["executable"])
        && entry::file(app, Access::READ_OK).as_deref() == Some(app)
}

fn working_dir(root: &Path, body: &Path, (cwd, mode): (&Path, MigotoMode)) -> io::Result<()> {
    if !cwd.starts_with(root) {
        return Err(error("DX12 3DMigoto 工作目录必须位于已登记的游戏根内。"));
    }
    if dos_invalid(cwd) {
        return Err(error("DX12 3DMigoto 工作目录无法表示为 Windows 路径。"));
    }
    // 适配器先从工作目录加载配置，不能允许其他目录遮蔽会话配置。
    if mode.definition().body_cwd && cwd != body {
        return Err(error("ZZMIDX12 工作目录必须是已登记本体所在目录。"));
    }
    Ok(())
}

pub(super) fn entry_info(target: &Value, files: &Value, mode: MigotoMode) -> io::Result<Value> {
    if mode.bridge_strategy()? != BridgeStrategy::Mounted {
        return Err(error("加载器资源未登记挂载执行策略。"));
    }
    route(target)?;
    let base = path(&target["gameDir"]).canonicalize()?;
    let registered = target["entry"].as_str().unwrap_or_default();
    let app = base.join(registered);
    if !valid_app(registered, &app, files) {
        return Err(error("DX12 3DMigoto 仅支持此游戏登记的 Windows 本体入口。"));
    }
    let body = app.parent().expect("已检查绝对入口");
    working_dir(&base, body, (path(&files["cwd"]), mode))?;
    check_slots(body, mode)?;
    // 设备号和 inode 使用十进制字符串，避免 JSON 数字丢失精度。
    let dir = body.symlink_metadata()?;
    let file = app.symlink_metadata()?;
    if !dir.is_dir() || !file.is_file() {
        return Err(error("已登记游戏入口在 DX12 暂存期间发生变化，请重新检查游戏安装。"));
    }
    let id = |m: fs::Metadata| format!("{}:{}", m.dev(), m.ino());
    Ok(json!({"loader":mode,"body":body,"entry":app,"bodyIdentity":id(dir),"entryIdentity":id(file)}))
}

// 每种协议只消费对应的清单字段，原版插件与原生库可同时登记。
pub(super) fn build(
    snapshot: &Value,
    (target, files): (&Value, &Value),
    (mode, args): (MigotoMode, Vec<String>),
) -> io::Result<(Value, Value)> {
    // 选定的依赖使用该任务的部署收据，玩家只能选择模式。
    let resources = runtime_files::resources(mode, snapshot)?;
    let mut dx12 = entry_info(target, files, mode)?;
    dx12.as_object_mut().expect("入口对象").extend(resources.as_object().expect("资源对象").clone());
    dx12["dataDir"] = snapshot["dataDir"].clone();
    dx12["taskId"] = snapshot["taskId"].clone();
    // 暂存和挂载只接受本次实际选择的加载器工作区。
    dx12["workspace"] = json!(mode.workspace());
    let options = &snapshot["options"];
    let source = runtime_files::bridge(path(&options["executable"]))?;
    let args = plan::renderer(
        args,
        options["arguments"].as_str().unwrap_or_default(),
        snapshot[&mode.definition().argument_field]["argument"].as_str().unwrap_or_default(),
    )?;
    // 挂载脚本使用短路径，独占创建在实际启动时进行。
    let root = PathBuf::from(format!("/tmp/ssmt4-dx12-{}", Uuid::new_v4()));
    let directory = root.join("bridge");
    let file = directory.join(contract::FILE);
    // Windows 收到原始参数数组，不再经过 DX11 的引号拼接。
    let config = json!({"game":{"executable":windows_path(path(&files["executable"])),
        "cwd":windows_path(path(&files["cwd"])),"args":args}});
    let bridge = json!({"root":root,"directory":directory,"source":source,"path":file,"config":config,
        "argv":[directory.join("ssmt4-bridge.exe"),"--config",windows_path(&file)]});
    Ok((bridge, dx12))
}

pub(super) fn overrides(result: &Value, (bridge, dx12): (&Value, &Value), mode: MigotoMode) -> io::Result<Value> {
    // 只合成影响最终游戏的字段，避免覆盖稍后暂存的 PROTONPATH。
    let keys = super::super::environment::bridge()?;
    let env = windows::inherited_bridge_environment(&result["env"], keys);
    // UMU 需要显式暴露本体与外部资源，并保持玩家的目录顺序。
    let paths = json!({"root":bridge["root"],"directory":bridge["directory"],"body":dx12["body"],
        "umu":result["proton"]["umu"].is_string(),"original":dx12["original"],"overtone":dx12["overtone"]});
    windows::dx12_environment(&json!({"paths":paths,"env":env}), mode)
}
