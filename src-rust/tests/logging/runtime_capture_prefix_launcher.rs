//! 临时游戏资源和安装收据通过真实助手验证渠道启动路由。
use super::*;
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader},
    net::Shutdown,
    os::unix::net::UnixStream,
};

#[path = "runtime_capture_migoto_deployment.rs"]
mod deployment;
#[path = "runtime_capture_workspace_collision.rs"]
mod workspace_collision;

// 键、目录和可执行文件名均为合成值，测试不能退回任何真实游戏的特例。
const GAME: &str = "harbor-lights";
const PLAN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ENTRY: &str = "HarborGame.exe";
const HUB: &str = "Program Files/Harbor Tools/HarborPortal.exe";
const SPEC: &str = "manifests/launchers/press.json";

// 默认渠道不要求启动器；安装收据必须优先于当前的资源默认值。
const CONFIG: &str = r#"type='game'
id='harbor-lights'
game='Harbor Lights'
version=1
default_channel='public'
[entrypoints]
catalog='manifests/index.json'
icon='icon.png'
[channels.public]
name='Public'
[channels.press]
name='Press'
[channels.press.prefix_launcher]
name='Harbor Portal'
path='Program Files/Harbor Tools/HarborPortal.exe'
installer='manifests/launchers/press.json'
"#;

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

// 生成交付清单时同时固定活跃登记所使用的两种修订，便于分别模拟正式更新和盘上篡改。
fn write_source(dir: &Path, config: &str) -> io::Result<(String, String)> {
    fs::create_dir_all(dir.join("manifests/launchers"))?;
    let config = config.as_bytes();
    let index = br#"{"schema":2,"type":"game-install","gameId":"harbor-lights","releases":[]}"#;
    let spec = serde_json::to_vec(&json!({
        "url":"https://assets.example.test/installer.exe?public=1", "filename":"SetupTool.exe", "size":40, "sha256":PLAN
    }))?;
    let icon = b"\x89PNG\r\n\x1a\n";
    let mut files = Vec::new();
    for (path, bytes) in
        [("sources.toml", config), ("icon.png", icon.as_slice()), ("manifests/index.json", index.as_slice()), (SPEC, spec.as_slice())]
    {
        fixture_file(&dir.join(path), bytes)?;
        files.push(json!({"path":path,"size":bytes.len(),"sha256":digest(bytes)}));
    }
    // 配置和媒体修订用于普通资源；要求启动器时另外固定完整描述符。
    let package = serde_json::to_vec(&json!({"schema":1,"type":"game","id":GAME,"files":files}))?;
    fixture_file(&dir.join("manifests/package.json"), &package)?;
    let display = [digest(config), digest(icon), digest(index)].join("\n");
    Ok((digest(display.as_bytes()), digest(&package)))
}

fn register_source(data: &Path, db: &Connection) -> TestResult {
    let (display, stamp) = write_source(&data.join("resource/Game/Harbor"), CONFIG)?;
    let sql = "INSERT INTO game_resources (id,folder,name,config_version,catalog,icon,background,channels,default_channel,default_quality,revision)
        VALUES (?1,'Harbor','Harbor Lights',1,'manifests/index.json','icon.png','','[]','public','',?2)";
    let inserted = db.execute(sql, (GAME, format!("{display}:{stamp}")))?;
    assert_eq!(inserted, 1);
    Ok(())
}

// 原生读者会检查真实磁盘收据，而不是只看 SQLite 行或展示名称。
fn receipt(task: &Path, (folder, channel): (&str, &str), entry: &str) -> io::Result<()> {
    fixture_file(
        &task.join(".ssmt4-game.json"),
        format!(
            r#"{{"jobId":41,"gameId":"{GAME}","folder":"{folder}","channel":"{channel}","quality":"default","version":"1","entry":"{entry}","planSha256":"{PLAN}"}}"#
        ),
    )
}

// 已装启动器和游戏本体都留一个入口文件，路径错误不能被文件缺失掩盖。
fn install(data: &Path, db: &Connection, entry: &str) -> TestResult {
    let task = data.join("Game/41");
    let hub = task.join("Prefix/drive_c").join(HUB);
    // Portal 与本体同时存在才能证明选择由已校验的渠道决定，而不是路径可访问性。
    fs::create_dir_all(task.join("Body"))?;
    let parent = hub.parent().ok_or_else(|| io::Error::other("测试缺少安装路径"))?;
    fs::create_dir_all(parent)?;
    let path = match entry.strip_prefix("C:/") {
        Some(relative) => task.join("Prefix/drive_c").join(relative),
        None => task.join("Body").join(entry),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fixture_file(&path, "")?;
    fixture_file(&hub, "")?;
    let inserted = db.execute(
        "INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
         VALUES (?1,41,'Body','press','default','1',?2,?3)",
        (GAME, entry, PLAN),
    )?;
    assert_eq!(inserted, 1);
    receipt(&task, ("Body", "press"), entry)?;
    Ok(())
}

// 预览与路径查询都走桌面使用的 stdin 协议，不直接调用工作进程。
fn profile_reply(home: &Path, action: &str, profile: &Value) -> io::Result<Output> {
    complete(app(home).args(["ui-game-profile", action, GAME]), std::slice::from_ref(profile))
}

fn expect_path(home: &Path, profile: &Value, expected: &Path) -> TestResult {
    let output = profile_reply(home, "paths", profile)?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let paths: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(paths["executable"], json!(expected.canonicalize()?));
    Ok(())
}

// 每次请求独立启动宿主，防止驻留缓存掩盖 SQLite 没有保存离线要求。
fn status(home: &Path) -> io::Result<Value> {
    let mut child = app(home).arg("download-center-host").stdin(Stdio::piped()).spawn()?;
    let response = status_request(&mut child);
    if response.is_err() {
        // 套接字卡住时仍回收子进程，保留最初的协议错误。
        let _stopped = child.kill();
        child.wait()?;
        return response;
    }
    // stdin 关闭才能让宿主正常释放监听端和活动资源目录租约。
    drop(child.stdin.take());
    let exit = child.wait()?;
    assert!(exit.success(), "状态宿主退出：{exit}");
    response
}

// 从握手取实际套接字地址；不猜测临时 HOME 内的固定路径。
fn status_request(child: &mut Child) -> io::Result<Value> {
    let stdout = child.stdout.take().ok_or_else(|| io::Error::other("状态宿主没有握手流"))?;
    let mut greeting = String::new();
    BufReader::new(stdout).read_line(&mut greeting)?;
    let greeting: Value = serde_json::from_str(&greeting)?;
    let path = greeting["socket"].as_str().ok_or_else(|| io::Error::other("状态宿主缺少套接字路径"))?;
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(WAIT))?;
    writeln!(stream, "{}", json!({"op":"gameStatus","gameId":GAME}))?;
    stream.shutdown(Shutdown::Write)?;
    let reply: Value = serde_json::from_reader(stream)?;
    if reply["value"].is_null() {
        return Err(io::Error::other(format!("状态查询失败：{reply}")));
    }
    Ok(reply["value"]["installed"].clone())
}

fn rejected(output: Output, message: &str) {
    // 匹配拒绝原因，不能让无关的路径或运行环境故障掩盖门控失效。
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && errors.contains(message), "{}: {errors}", output.status);
}

// 不启动真实 Proton；预览仅需有效的本机工具布局。
fn check_migoto(home: &Path, db: &Connection, data: &Path) -> TestResult {
    executable(&home.join("proton"), "#!/bin/sh\nexit 1\n")?;
    fixture_file(&home.join("toolmanifest.vdf"), "")?;
    let profile = json!({"launch":{"migotoEnabled":true},
        "runtime":{"proton":{"version":"custom","directory":home,"pressureVessel":false}}});
    let saved = profile_reply(home, "save", &profile)?;
    assert!(saved.status.success(), "{}", String::from_utf8_lossy(&saved.stderr));
    let preview = profile_reply(home, "preview", &profile)?;
    // 使用 Proton 生成路径和命令预览，但夹具没有可运行的真实 Wine 环境。
    assert!(preview.status.success(), "{}", String::from_utf8_lossy(&preview.stderr));
    let output = String::from_utf8_lossy(&preview.stdout);
    assert!(output.contains("HarborPortal.exe"), "{output}");
    let enabled = db.execute("UPDATE migoto_global SET enabled=1 WHERE id=1", [])?;
    assert_eq!(enabled, 1);
    // 配置活动导入器后，预览为同一任务使用 Bridge，而不是把启动器拼到命令末尾。
    let sources = data.join("resource/3DMigoto");
    fs::create_dir_all(&sources)?;
    fixture_file(
        &sources.join("sources.toml"),
        format!("version='1.0.0'\n[[sources]]\nid='harbor'\nname='Harbor'\ngame_id='{GAME}'\nrepo='example/harbor'\n"),
    )?;
    // 此测试初始化资源后才登记导入器；两份夹具必须使用同一版本。
    let path = data.join("resource/resource/package.toml");
    let mut ledger: toml::Table = toml::from_str(&fs::read_to_string(&path)?)?;
    let table = ledger.get_mut("resources").and_then(toml::Value::as_table_mut);
    let resources = table.ok_or_else(|| io::Error::other("夹具账本缺少资源版本表"))?;
    resources.insert("3DMigoto".into(), toml::Value::String("1.0.0".into()));
    fixture_file(&path, toml::to_string(&ledger)?)?;
    // 原生预览不能丢弃两级开关已开启的快照，把已登记入口直接交给 Linux。
    let native = json!({"launch":{"migotoEnabled":true},"runtime":{"mode":"native"}});
    rejected(profile_reply(home, "preview", &native)?, "3DMigoto 需要 Proton");
    let preview = profile_reply(home, "preview", &profile)?;
    assert!(preview.status.success(), "{}", String::from_utf8_lossy(&preview.stderr));
    let command: Value = serde_json::from_slice(&preview.stdout)?;
    let command = command["command"].as_str().unwrap_or_default();
    assert!(command.contains("/3DMigoto/41/ssmt4-bridge.exe"), "{command}");
    assert!(!command.contains("HarborPortal.exe"), "{command}");
    assert!(!data.join("Game/41/Mod").try_exists()?);
    Ok(())
}

// 同一旧安装先学习已核验要求，再验证缺失、篡改和明确撤销是不同状态。
#[test]
fn prefix_launcher_routes_only_verified_receipt_channels() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (paths, db) = storage(home)?;
    let data = active_path(&paths, "data")?;
    register_source(data, &db)?;
    install(data, &db, ENTRY)?;
    let task = data.join("Game/41");
    // 本体和启动器属于同一个任务，切换渠道不能新建另一个任务来规避校验。
    let entry = task.join("Body").join(ENTRY);
    let hub = task.join("Prefix/drive_c").join(HUB);
    let implicit = json!({});
    let explicit = json!({"launch":{"executable":entry}});
    let metadata = json!({"name":"Harbor Portal","path":HUB});
    // 状态只投影运行描述符，不能把下载清单的 URL 或摘要交给页面。
    assert_eq!(status(home)?["prefixLauncher"], metadata);
    expect_path(home, &implicit, &hub)?;
    rejected(profile_reply(home, "paths", &explicit)?, "HarborPortal.exe");
    check_migoto(home, &db, data)?;

    // 源解析校验配置摘要；篡改后不得授权新路径或降级到游戏本体。
    let sources = data.join("resource/Game/Harbor/sources.toml");
    fixture_file(&sources, CONFIG.replace("HarborPortal.exe", "HostCommand.exe"))?;
    rejected(profile_reply(home, "paths", &explicit)?, "SHA-256");
    // 重新计算配置摘要仍不能替换原登记所固定的交付单。
    let resource = data.join("resource/Game/Harbor");
    let (plain, _) = CONFIG.split_once("[channels.press.prefix_launcher]").ok_or_else(|| io::Error::other("夹具缺少启动器"))?;
    write_source(&resource, plain)?;
    rejected(profile_reply(home, "paths", &explicit)?, "交付单 SHA-256");
    assert!(status(home)?["prefixLauncher"].is_null());
    write_source(&resource, CONFIG)?;
    fs::remove_file(sources)?;
    // 旧安装在第一次看到经过校验的配置时获得绑定，撤下来源仍选择同一启动器。
    assert_eq!(status(home)?["prefixLauncher"], metadata);
    expect_path(home, &implicit, &hub)?;
    rejected(profile_reply(home, "paths", &explicit)?, "HarborPortal.exe");
    // 只改一边时安装离线，不授权这个渠道的启动器缓存。
    receipt(&task, ("Body", "public"), ENTRY)?;
    let mismatched = status(home)?;
    assert_eq!(mismatched["online"], false);
    assert!(mismatched["prefixLauncher"].is_null());
    expect_path(home, &explicit, &entry)?;
    // 离线缓存中 press 的授权不能交给同任务的另一个渠道。
    let set_channel = "UPDATE game_installations SET channel=?2 WHERE game_id=?1";
    let changed = db.execute(set_channel, (GAME, "public"))?;
    assert_eq!(changed, 1);
    assert!(status(home)?["prefixLauncher"].is_null());
    expect_path(home, &implicit, &entry)?;
    let changed = db.execute(set_channel, (GAME, "press"))?;
    assert_eq!(changed, 1);
    receipt(&task, ("Body", "press"), ENTRY)?;
    let (revision, _) = write_source(&resource, plain)?;
    // 正式更新同一渠道但撤销启动器时，旧安装无需重装即可直启。
    let changed = db.execute("UPDATE game_resources SET revision=?2 WHERE id=?1", (GAME, revision))?;
    assert_eq!(changed, 1);
    assert!(status(home)?["prefixLauncher"].is_null());
    expect_path(home, &implicit, &entry)?;
    // 已核验的撤销也落盘，而不是只能在本次在线查询内生效。
    fs::remove_file(resource.join("sources.toml"))?;
    expect_path(home, &implicit, &entry)
}

#[test]
fn prefix_game_receipt_keeps_its_executable_and_blocks_rebuild() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (paths, db) = storage(home)?;
    let data = active_path(&paths, "data")?;
    register_source(data, &db)?;
    install(data, &db, "C:/Studio/Game.exe")?;
    // 提供一个同名外部可执行文件，证明不能覆盖已登记的前缀内入口。
    let entry = data.join("Game/41/Prefix/drive_c/Studio/Game.exe");
    let external = home.join("Game.exe");
    fixture_file(&external, "")?;
    let profile = json!({"launch":{"prefix":home,"executable":external}});
    let installed = status(home)?;
    assert_eq!(installed["entryInPrefix"], true);
    assert!(installed["prefixLauncher"].is_null());
    expect_path(home, &profile, &entry)?;
    // 重建拒绝必须来自已登记的程序位置，而不是路径输入不匹配。
    let rebuild = app(home).args(["ui-game-profile", "rebuild-prefix", GAME]).output()?;
    rejected(rebuild, "包含已安装的主程序");
    fs::remove_file(entry)?;
    rejected(profile_reply(home, "paths", &profile)?, "受管安装不可用");
    assert_eq!(status(home)?["entryInPrefix"], true);
    Ok(())
}

#[test]
fn publisher_repair_launch_uses_exact_receipt_without_saved_hooks() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (paths, db) = storage(home)?;
    let data = active_path(&paths, "data")?;
    register_source(data, &db)?;
    install(data, &db, "C:/Studio/Game.exe")?;
    let launch = |job| app(home).args(["ui-game-profile", "launch-publisher", GAME, job]).output();
    // 即使已经有有效的发行方入口，另一代次也不能启动它。
    rejected(launch("42")?, "没有可核实的官方启动器");
    if !supports_user_sessions() {
        return Ok(());
    }

    let hook = home.join("forbidden-hook");
    executable(&hook, "#!/bin/sh\nprintf ran > \"$HOME/hook-ran\"\nexit 64\n")?;
    let wrapper = home.join("umu-run");
    executable(&wrapper, "#!/bin/sh\ncase \"$1\" in *reg.exe) exit 0 ;; esac\nprintf '%s\\n' \"$@\" > \"$HOME/publisher-argv\"\n")?;
    executable(&home.join("proton"), "#!/bin/sh\nexit 64\n")?;
    fixture_file(&home.join("toolmanifest.vdf"), "")?;
    let tool = home.to_str().ok_or_else(|| io::Error::other("无效的夹具目录"))?;
    let imported = app(home).args(["ui-proton", "import", tool]).output()?;
    assert!(imported.status.success(), "{}", String::from_utf8_lossy(&imported.stderr));
    let profile = json!({"launch":{"executable":hook,"prefix":home,"cwd":home,"args":"--do-not-pass",
        "preScript":hook,"postScript":hook},"runtime":{"mode":"native","proton":{"version":format!("path:{tool}")}}});
    let saved = profile_reply(home, "save", &profile)?;
    assert!(saved.status.success(), "{}", String::from_utf8_lossy(&saved.stderr));

    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(home.to_owned()).chain(std::env::split_paths(&inherited)))?;
    let started = app(home).env("PATH", path).args(["ui-game-profile", "launch-publisher", GAME, "41"]).output()?;
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    assert!(!home.join("hook-ran").try_exists()?);
    let received = fs::read_to_string(home.join("publisher-argv"))?;
    assert_eq!(received.trim_end(), data.join("Game/41/Prefix/drive_c/Studio/Game.exe").display().to_string());
    Ok(())
}
