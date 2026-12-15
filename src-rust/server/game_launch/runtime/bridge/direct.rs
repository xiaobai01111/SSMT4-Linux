//! DX11 直启与发行方启动链共享配置格式，只有直启接收本体参数。
use super::*;

// 普通参数无需添加引号，空字符串必须成为一个独立参数。
fn quote(value: String) -> String {
    if !value.is_empty() && !value.contains(|c: char| c.is_whitespace() || c == '"') {
        return value;
    }
    let mut result = String::from("\"");
    let mut count = 0;
    // Windows 解析器会消费引号前的反斜线。尾部同样位于结束引号之前。
    for c in value.chars() {
        if c == '\\' {
            count += 1;
            continue;
        }
        result.extend(std::iter::repeat_n('\\', if c == '"' { count * 2 + 1 } else { count }));
        result.push(c);
        count = 0;
    }
    result.extend(std::iter::repeat_n('\\', count * 2));
    result.push('"');
    result
}

fn registered(target: &Value, files: &Value) -> io::Result<()> {
    let root = path(&target["gameDir"]).canonicalize()?;
    let app = root.join(path(&target["entry"])).canonicalize()?;
    if app != path(&files["executable"]) || !exe(&app) {
        return Err(error("3DMigoto 仅支持此游戏登记的 Windows 入口。"));
    }
    // 独立导入只授权登记目录内的工作目录。
    if target["imported"] == true && !path(&files["cwd"]).starts_with(root) {
        return Err(error("3DMigoto 工作目录必须位于已登记的外部游戏根内。"));
    }
    Ok(())
}

fn game(snapshot: &Value, files: &Value, (mode, args): (MigotoMode, Vec<String>)) -> io::Result<Value> {
    if snapshot["importer"].as_str().unwrap_or_default().is_empty() {
        return Err(error("此游戏没有已登记的 DX11 3DMigoto 导入器。"));
    }
    // 由资源提供唯一的渲染参数，不从导入器名称推导。
    let flag = snapshot[&mode.definition().argument_field]["argument"]
        .as_str()
        .filter(|s| migoto::valid_renderer_argument(s))
        .ok_or_else(|| error("此导入器缺少有效的 DX11 直启参数。请更新 3DMigoto 资源或检查清单中 [sources.dx11] 的 argument。"))?;
    let options = &snapshot["options"];
    let args = plan::renderer(args, options["arguments"].as_str().unwrap_or_default(), flag)?;
    let name = path(&files["executable"]).file_name().and_then(|s| s.to_str());
    let method = if options["method"] == "shell" { "Shell" } else { "Native" };
    // 只在导入器配置内引用 Windows 参数，外层命令始终为原始参数数组。
    Ok(json!({"start_exe":name,"start_args":args.into_iter().map(quote).collect::<Vec<_>>(),
        "work_dir":windows_path(path(&files["cwd"])),"process_name":name,"process_start_method":method}))
}

fn invalid_body() -> io::Error {
    error("3DMigoto 需要已登记且可读取的游戏本体 EXE，不能选择官方启动器。")
}

fn publisher_body(snapshot: &Value, target: &Value, files: &Value) -> io::Result<PathBuf> {
    if files["entryInPrefix"] == true {
        return Ok(path(&snapshot["publisherBody"]).to_owned());
    }
    // 分离启动器只使用同一登记根下的正文，C 盘入口则由宿主查询已绑定的本体。
    let root = path(&target["gameDir"]).canonicalize()?;
    let relative = path(&target["entry"]);
    if !relative.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
        return Err(invalid_body());
    }
    Ok(root.join(relative))
}

fn publisher(body: &Path, launcher: &Path) -> io::Result<Value> {
    if !exe(body) || entry::file(body, Access::READ_OK).as_deref() != Some(body) {
        return Err(invalid_body());
    }
    // 路径不同仍可能是同一个文件的硬链接。
    let first = launcher.metadata()?;
    let second = body.metadata()?;
    if first.ino() == second.ino() && first.dev() == second.dev() {
        return Err(invalid_body());
    }
    if dos_invalid(launcher) || dos_invalid(body) {
        return Err(error("3DMigoto 的启动器和游戏本体需要可用的 Windows 路径。"));
    }
    Ok(json!({"start_exe":windows_path(launcher),"start_args":[],"work_dir":windows_path(body.parent().ok_or_else(invalid_body)?),
        "process_name":windows_path(body),"process_start_method":"Publisher"}))
}

fn route(snapshot: &Value, (target, files): (&Value, &Value), selected: (MigotoMode, Vec<String>)) -> io::Result<(Option<PathBuf>, Value)> {
    if target["launcher"].is_string() {
        return Err(error("此游戏已配置另一 Windows 启动前置，不能同时使用 3DMigoto。"));
    }
    if files["entryInPrefix"] != true && target["prefixLauncher"].is_null() {
        registered(target, files)?;
        return Ok((None, game(snapshot, files, selected)?));
    }
    let body = publisher_body(snapshot, target, files)?;
    let game = publisher(&body, path(&files["executable"]))?;
    // 发行方启动器不透传游戏参数。
    if !selected.1.is_empty() || !snapshot["options"]["arguments"].as_str().unwrap_or_default().trim().is_empty() {
        return Err(error("请清空游戏和 3DMigoto 附加参数，在发行方启动器内配置游戏参数和 DirectX 11。"));
    }
    Ok((Some(body), game))
}

// 界面枚举统一转换为 Windows Bridge 的协议文本。
fn priority(options: &Value) -> io::Result<&'static str> {
    match options["priority"].as_str().unwrap_or("normal") {
        "normal" => Ok("Normal"),
        "idle" => Ok("Low"),
        "belowNormal" => Ok("Below Normal"),
        "aboveNormal" => Ok("Above Normal"),
        "high" => Ok("High"),
        _ => Err(error("3DMigoto 的 Bridge 启动选项无效。")),
    }
}

pub(super) fn build(snapshot: &Value, (target, files): (&Value, &Value), selected: (MigotoMode, Vec<String>)) -> io::Result<Value> {
    // 兼容历史快照，只有显式布尔值可以开启文件变更。
    let policy = match snapshot.get("optimizeDx11Ini") {
        None => false,
        Some(Value::Bool(enabled)) => *enabled,
        _ => return Err(error("3DMigoto 的 optimizeDx11Ini 必须是布尔值。")),
    };
    let options = &snapshot["options"];
    // 两种路由使用相同的超时和优先级设置。
    let (body, mut game) = route(snapshot, (target, files), (selected.0, selected.1))?;
    game["process_priority"] = json!(priority(options)?);
    game["process_timeout"] = options["timeout"].clone();
    let app = body.as_deref().unwrap_or_else(|| path(&files["executable"]));
    let paths = runtime_files::layout(snapshot, selected.0.workspace())?;
    // 引用部署目录和真实正文。用户配置及资源策略始终留在 Linux 侧。
    let config = json!({"game":game,
        "paths":{"importer_folder":windows_path(path(&paths["importer"])),"game_folder":windows_path(app.parent().ok_or_else(invalid_body)?),
            "game_exe":app.file_name().and_then(|s|s.to_str())},
        "migoto":{"use_hook":body.is_none() && options["injection"]=="hook"}});
    // 生成计划时只分配随机路径，实际启动时再独占创建。
    let root = PathBuf::from(format!("/tmp/ssmt4-dx11-{}", Uuid::new_v4()));
    let file = root.join(contract::FILE);
    Ok(json!({"path":file,"ini":root.join(&migoto::artifacts::importer_layout()?.config),"runtimeDir":root,"paths":paths,"options":options,
        "importer":snapshot["importer"],"mode":selected.0,"optimizeDx11Ini":policy,"publisherBody":body,
        "config":config,"argv":[paths["bridge"],"--config",windows_path(&file)]}))
}

fn vacant(dir: &Path, name: &str) -> io::Result<()> {
    // 包括悬空链接在内，用户已有的配置不能被会话遮蔽、备份或替换。
    for entry in fs::read_dir(dir)? {
        if entry?.file_name().eq_ignore_ascii_case(name) {
            return Err(error(&format!("游戏入口或工作目录已存在 {name}，请先处理冲突；文件没有被修改。")));
        }
    }
    Ok(())
}

pub(super) fn session(input: &Value) -> io::Result<Value> {
    let bridge = &input["bridge"];
    let files = &input["files"];
    let body = bridge["publisherBody"].as_str().map(Path::new);
    let app = body.unwrap_or_else(|| path(&files["executable"]));
    let dir = app.parent().ok_or_else(invalid_body)?;
    let name = &migoto::artifacts::importer_layout()?.config;
    vacant(dir, name)?;
    // 发行方链的工作目录即正文目录，直启还需要检查用户指定的工作目录。
    let cwd = path(&files["cwd"]);
    if body.is_none() && dir != cwd {
        vacant(cwd, name)?;
    }
    let mut check = json!({"dataDir":path(&bridge["paths"]["root"]).parent(),"taskId":path(&bridge["paths"]["task"]).file_name().and_then(|s|s.to_str()),
        "kind":"launch","importer":bridge["importer"]});
    if let Some(mode) = bridge.get("mode") {
        check["mode"] = mode.clone();
    }
    // 前置脚本执行后重新验签，与界面预检共享证据读取逻辑。
    let mut config = bridge["config"].clone();
    config["signatures"] = migoto::dx11::check(&check)?;
    contract::compatible(path(&bridge["paths"]["bridge"]))?;
    Ok(json!({"config":config,"executable":app}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_arguments_are_quoted_only_for_the_direct_contract() {
        assert_eq!(quote(String::new()), r#""""#);
        assert_eq!(quote("x\\".into()), "x\\");
        // 引号或末尾空格前的反斜线在 Windows 分词后应保持不变。
        assert_eq!(quote("a b\\".into()), "\"a b\\\\\"");
        assert_eq!(quote("a\\\"b".into()), "\"a\\\\\\\"b\"");
    }
}
