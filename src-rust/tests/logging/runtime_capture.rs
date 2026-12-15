//! 使用真实配置助手、Node 执行器和本机程序，不能以两个独立解析器替代会话隔离。

use super::*;
use rusqlite::Connection;
use std::{os::unix::fs::PermissionsExt, process::Child};

#[path = "runtime_capture_migoto.rs"]
mod migoto;
#[path = "runtime_capture_prefix_launcher.rs"]
mod prefix_launcher;
#[path = "runtime_capture_proton.rs"]
mod proton;
#[path = "runtime_capture_raw.rs"]
mod raw;
#[path = "runtime_capture_session.rs"]
mod session;

// 会话交接以可见状态为同步点，固定超时只用于报告夹具迟滞。
const WAIT: std::time::Duration = std::time::Duration::from_secs(8);

fn supports_user_sessions() -> bool {
    // 保留真实的 XDG 运行目录和总线；只在没有目标平台能力时跳过。
    let supported = std::env::var_os("XDG_RUNTIME_DIR").is_some()
        && Path::new("/sys/fs/cgroup/cgroup.controllers").is_file()
        && Command::new("systemctl")
            .args(["--user", "show-environment"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
    if !supported {
        eprintln!("跳过游戏会话测试：没有可用的 systemd 用户管理器和 cgroup v2");
    }
    supported
}

fn session(home: &Path, id: &str) -> io::Result<Value> {
    // 查询回执与桥接日志分流，不能从诊断文本还原会话阶段。
    let output = app(home).args(["ui-game-profile", "session", id]).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!("查询 {id} 会话失败：{}", String::from_utf8_lossy(&output.stderr))));
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn assert_launch_busy(output: Output) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && error.contains("游戏或前缀正在使用"), "{error}");
}

// 固定 Node 执行器并隔离 XDG 路径，避免开发机设置掩盖实际配置路径。
fn app(home: &Path) -> Command {
    let mut cmd = Command::new(APP);
    cmd.current_dir(home)
        .env_remove(ssmt4_linux::RESOURCE_ENV)
        .env_remove("SSMT4_DESKTOP_PORT")
        .env_remove("SSMT4_DESKTOP_BUSINESS")
        .env_remove("XDG_DATA_HOME")
        .env("HOME", home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        // 故意指定不存在的旧解释器，验证游戏启动不依赖 Electron 或 Node。
        .env("SSMT4_RUNTIME_NODE", "/missing/node")
        .env_remove("SSMT4_RAW_GAME_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn save_launch((home, db): (&Path, &Connection), id: &str, profile: &Value) -> TestResult {
    // 走真实的登记和配置保存路径，让测试也能命中加载、校验与锁定代码。
    let inserted = db.execute("INSERT INTO game_resources VALUES(?1, ?1, ?1, 1, '', '', '', '[]', '', '', '')", [id])?;
    assert_eq!(inserted, 1, "本次游戏登记不能复用已有行");
    let mut save = app(home);
    save.args(["ui-game-profile", "save", id]).env_remove("SSMT4_RUNTIME_NODE");
    let output = complete(&mut save, std::slice::from_ref(profile))?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

fn launch((home, db): (&Path, &Connection), id: &str, exe: &Path) -> Result<Child, Box<dyn std::error::Error>> {
    save_launch((home, db), id, &json!({"runtime":{"mode":"native"},"launch":{"executable":exe,"args":id,"cwd":home}}))?;
    Ok(app(home).args(["ui-game-profile", "launch", id]).spawn()?)
}

fn fixture_file(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    // 指明失败的测试夹具，不与游戏自身的启动或日志错误混淆。
    let written = fs::write(path, bytes);
    written.map_err(|error| io::Error::new(error.kind(), format!("写入夹具 {}：{error}", path.display())))
}

fn fixture_database(home: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
    // 合成游戏和离线缓存不需要随包资源。先核对两个根，防止把测试配置写入开发库。
    let output = app(home).arg("storage-bootstrap").output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let layout: Value = serde_json::from_slice(&output.stdout)?;
    let root = home.join(".SSMT4-Linux");
    assert_eq!(active_path(&layout, "data")?, root);
    assert_eq!(active_path(&layout, "config")?, root.join("config"));
    let db = Connection::open(root.join("config/ssmt4.sqlite3"))?;
    Ok(db)
}

fn storage(home: &Path) -> Result<(Value, Connection), Box<dyn std::error::Error>> {
    // 首次启动负责初始化数据库；失败时保留宿主给出的实际原因。
    let bootstrap = app(home).current_dir(env!("CARGO_MANIFEST_DIR")).output()?;
    assert!(bootstrap.status.success(), "{}", String::from_utf8_lossy(&bootstrap.stderr));
    // 从活动布局快照读取配置目录，测试不依赖发行版的 XDG 缺省位置。
    let snapshot = app(home).arg("ui-storage").output()?;
    assert!(snapshot.status.success(), "{}", String::from_utf8_lossy(&snapshot.stderr));
    let paths: Value = serde_json::from_slice(&snapshot.stdout)?;
    let db = Connection::open(active_path(&paths, "config")?.join("ssmt4.sqlite3"))?;
    Ok((paths, db))
}

fn active_path<'a>(layout: &'a Value, kind: &str) -> io::Result<&'a Path> {
    layout["active"][kind].as_str().map(Path::new).ok_or_else(|| io::Error::other(format!("布局回执缺少活动目录：{kind}")))
}

fn finish_profile_request(mut child: Child) -> io::Result<Output> {
    // 夹具可能仍持资源写锁。回收超时的子进程以便测试报告真正的锁序回归。
    let deadline = std::time::Instant::now() + WAIT;
    while child.try_wait()?.is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::other("档案请求未在期限内退出"));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.wait_with_output()
}

#[test]
fn home_profile_read_does_not_wait_for_the_resource_writer() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let db = fixture_database(home)?;
    let exe = home.join("native-game");
    executable(&exe, "#!/bin/sh\nexit 0\n")?;
    let profile = json!({"runtime":{"mode":"native"},"launch":{"executable":exe,"cwd":home}});
    let id = "home-game";
    save_launch((home, &db), id, &profile)?;

    // 首页同时取图和已保存配置。模拟图像助手持有活动资源目录的排他锁。
    let resource = home.join(".SSMT4-Linux/resource");
    fs::create_dir_all(&resource)?;
    let writer = fs::File::open(&resource)?;
    writer.lock()?;
    let read = ["ui-game-profile", "read", id];
    let response = finish_profile_request(app(home).args(read).spawn()?)?;
    assert!(response.status.success(), "{}", String::from_utf8_lossy(&response.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&response.stdout)?, profile);
    // 预检仍然要选择游戏运行声明，对同一个锁保持原有的争用处理。
    let preview = finish_profile_request(app(home).args(["ui-game-profile", "preview", id]).spawn()?)?;
    assert!(!preview.status.success());
    assert!(String::from_utf8_lossy(&preview.stderr).contains("Another session is writing this metadata"));
    writer.unlock()?;
    Ok(())
}

#[test]
fn home_launch_retries_a_short_resource_write_and_reports_persistent_contention() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let db = fixture_database(home)?;
    let id = "home-game";
    save_launch((home, &db), id, &json!({"launch": {}}))?;
    let resource = home.join(".SSMT4-Linux/resource");
    fs::create_dir_all(&resource)?;
    let writer = fs::File::open(resource)?;
    writer.lock()?;

    let launch = ["ui-game-profile", "launch", id];
    let start = std::time::Instant::now();
    let busy = finish_profile_request(app(home).args(launch).spawn()?)?;
    // 长时间锁争用须交付原诊断。过快失败和无限等锁都无法通过。
    assert!(start.elapsed() >= std::time::Duration::from_millis(500));
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("Another session is writing this metadata"));

    let mut retry = app(home).args(launch).spawn()?;
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert!(retry.try_wait()?.is_none());
    // 模拟资源写者提交期间档案发生变化。重试必须重新走当前档案的真实校验。
    let rows = db.execute("UPDATE game_launch_profiles SET profile=?1 WHERE game_id=?2", [r#"{"launch":[]}"#, id])?;
    assert_eq!(rows, 1);
    writer.unlock()?;
    let after = finish_profile_request(retry)?;
    assert!(!after.status.success());
    assert!(String::from_utf8_lossy(&after.stderr).contains("游戏配置分组必须是对象"));
    Ok(())
}

#[test]
fn concurrent_native_apps_keep_real_exit_codes_and_output() -> TestResult {
    if !supports_user_sessions() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    let exe = home.join("native-game");
    // 夹具用两个启动标记确认并发发生；超时退出不能冒充预期的游戏退出码。
    // 两个游戏共享测试 HOME，但不共享游戏锁；普通输出保留其来源、等级和真实退出码。
    executable(
        &exe,
        "#!/bin/sh\n: > \"$1.started\"\nn=0\nuntil [ -f first-app.started ] && [ -f second-app.started ]; do n=$((n+1)); [ \"$n\" -lt 150 ] || exit 43; sleep .02; done\nprintf '%s-output\\n' \"$1\"\nprintf 'warning: sample\\n' >&2\nprintf 'token=private-demo-value\\n'\n[ \"$1\" = first-app ] || exit 17\n",
    )?;
    let first = launch((home, &db), "first-app", &exe)?;
    let second = launch((home, &db), "second-app", &exe)?;
    assert!(first.wait_with_output()?.status.success());
    assert!(!second.wait_with_output()?.status.success());
    let first = find_log(home, r#" "first-app""#)?;
    let second = find_log(home, r#" "second-app""#)?;
    assert!(first.contains("INFO [application.exit] 游戏命令已退出（exitCode=0）"));
    assert!(second.contains("WARNING [application.exit] 游戏命令已退出（exitCode=17）"));
    for (logs, id, other) in [(&first, "first-app", "second-app"), (&second, "second-app", "first-app")] {
        assert!(logs.contains("WARNING [application.stderr] warning: sample"), "{logs}");
        assert!(logs.contains("INFO [application.stdout] token=private-demo-value"), "{logs}");
        assert!(logs.contains(&format!("INFO [application.stdout] {id}-output")), "{logs}");
        assert!(!logs.contains(&format!("{other}-output")), "{logs}");
    }
    Ok(())
}

fn find_log(home: &Path, expected: &str) -> io::Result<String> {
    // 夹具初始化也运行了一次宿主，按唯一消息定位目标而不是按文件顺序猜测。
    for path in session_parts(home)? {
        let text = fs::read_to_string(path)?;
        if text.contains(expected) {
            return Ok(text);
        }
    }
    Err(io::Error::new(io::ErrorKind::NotFound, format!("缺少日志 {expected}")))
}

fn wait_for(path: &Path) -> io::Result<()> {
    let start = std::time::Instant::now();
    // 只等待尚未生成的同步点；权限或路径错误应立即失败而不是报超时。
    while !path.try_exists()? {
        if start.elapsed() > WAIT {
            return Err(io::Error::other(format!("游戏夹具未到达同步点：{}", path.display())));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Ok(())
}

#[test]
fn lost_supervisor_releases_session_lease_without_faking_game_crash() -> TestResult {
    if !supports_user_sessions() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    let exe = home.join("wait-game");
    let post = home.join("post");
    let id = "interrupted-app";
    // 只杀 Rust CLI；游戏继续等待本次夹具的放行，Node 仍需执行后置脚本。
    executable(
        &exe,
        "#!/bin/sh\n: > ready\nn=0\nuntil [ -e release ]; do n=$((n+1)); [ \"$n\" -lt 600 ] || exit 43; sleep .02; done\n: > finished\n",
    )?;
    executable(&post, "#!/bin/sh\n: > post-finished\n")?;
    save_launch(
        (home, &db),
        id,
        &json!({"runtime":{"mode":"native"},
        "launch":{"executable":exe,"postScript":post,"cwd":home}}),
    )?;
    let mut helper = app(home).args(["ui-game-profile", "launch", id]).spawn()?;
    wait_for(&home.join("ready"))?;
    let live = session(home, id)?;
    assert_eq!(live["phase"], "running");
    helper.kill()?;
    // 原生 CLI 已失联，查询和拒绝重开都不能依赖其内存状态。
    assert!(!helper.wait()?.success());
    assert_eq!(session(home, id)?, live);
    assert_launch_busy(app(home).args(["ui-game-profile", "launch", id]).output()?);
    fixture_file(&home.join("release"), b"")?;
    wait_for(&home.join("finished"))?;
    wait_for(&home.join("post-finished"))?;
    // Node 持有同一登记到后置脚本结束；看到终态前不会误报空闲。
    assert_eq!(session::wait_for_phase(home, id, "idle")?, json!({"phase":"idle"}));
    // 监督器没有观察到系统退出，日志不能凭空补一个退出结果。
    for path in session_parts(home)? {
        assert!(!fs::read_to_string(&path)?.contains("[application.exit]"));
        assert_unlocked(&path)?;
    }
    Ok(())
}

// 可执行位也是夹具的一部分，不能把内核拒绝启动误认成脚本的业务退出。
fn executable(path: &Path, script: &str) -> io::Result<()> {
    fixture_file(path, script)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[test]
fn corrupt_profile_logs_preparation_failure_without_pid_or_preview_session() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    save_launch((home, &db), "prep-app", &json!({"launch": {}}))?;
    // 有效 JSON，但组类型损坏。装载阶段早于原生 Options 和 Node。
    assert_eq!(db.execute("UPDATE game_launch_profiles SET profile = ?1 WHERE game_id = 'prep-app'", [r#"{"launch":[]}"#])?, 1);
    let preparation = app(home).args(["ui-game-profile", "launch", "prep-app"]).output()?;
    assert!(!preparation.status.success());
    assert!(String::from_utf8_lossy(&preparation.stderr).contains("配置分组"));
    // 预览即使验证失败，也不能写入另一次运行会话。
    let preview = app(home).args(["ui-game-profile", "preview", "prep-app"]).output()?;
    assert!(!preview.status.success());
    let logs = find_log(home, "游戏启动阶段失败：准备")?;
    assert!(!logs.contains("游戏命令已启动") && !logs.contains("[application.exit]"));
    assert_eq!(session_parts(home)?.len(), 2);
    Ok(())
}

#[test]
fn post_script_failure_does_not_replace_actual_game_status() -> TestResult {
    if !supports_user_sessions() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    let game = home.join("game");
    let post = home.join("post");
    // 两个退出码刻意不同，不能把后置脚本的故障当成游戏的退出结果。
    executable(&game, "#!/bin/sh\nprintf 'ordinary-exit\\n'\nexit 17\n")?;
    executable(&post, "#!/bin/sh\nprintf 'permission denied: token=must-not-be-in-session\\n' >&2\nexit 5\n")?;
    save_launch((home, &db), "post-app", &json!({"runtime":{"mode":"native"},"launch":{"executable":game,"postScript":post,"cwd":home}}))?;
    let after = app(home).args(["ui-game-profile", "launch", "post-app"]).output()?;
    assert!(!after.status.success());
    // 非零回执同时描述两个阶段；带标识的日志则仍记录实际游戏状态。
    let errors = String::from_utf8_lossy(&after.stderr);
    assert!(errors.contains("游戏启动命令非正常退出（17）。"), "{errors}");
    assert!(errors.contains("启动后脚本失败"), "{errors}");
    let logs = find_log(home, "游戏命令已退出（exitCode=17）")?;
    assert!(logs.contains("INFO [application.stdout] ordinary-exit"));
    assert!(logs.contains("游戏启动阶段失败：启动后脚本"));
    assert!(logs.contains("游戏命令已退出（exitCode=17）"));
    assert!(!logs.contains("must-not-be-in-session"));
    Ok(())
}

#[test]
fn save_paths_and_preview_work_without_a_node_runtime() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    // 使用无安装清单的通用测试程序，名称不对应任何内置资源。
    let id = "generic-app";
    let exe = home.join("app");
    executable(&exe, "#!/bin/sh\ntouch started\n")?;
    let profile = json!({"runtime":{"mode":"native"},"launch":{"executable":exe,"args":"--file \"${GAME_DIR}/a b\" \"\"","env":[{"key":"CUSTOM","value":"42"}]}});
    save_launch((home, &db), id, &profile)?;
    // 查询使用草稿，不能依赖 Electron 提供解释器或运行真实程序。
    for action in ["paths", "preview"] {
        let mut cmd = app(home);
        cmd.args(["ui-game-profile", action, id]).env_remove("SSMT4_RUNTIME_NODE");
        let output = complete(&mut cmd, std::slice::from_ref(&profile))?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let result: Value = serde_json::from_slice(&output.stdout)?;
        if action == "paths" {
            assert_eq!(result, json!({"executable":exe,"cwd":home}));
        } else {
            assert_eq!(result["command"], format!("{} --file \"{}/a b\" \"\"", exe.display(), home.display()));
        }
    }
    // 路径查询和预览都不能产生真实启动的副作用。
    assert!(!home.join("started").exists());
    Ok(())
}

#[test]
fn invalid_launch_options_leave_the_saved_profile_intact() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    let id = "validate-launch";
    // 保存不检查路径是否在线，也不探测占位符对应的运行时组件。
    let valid = json!({"launch":{"executable":"/not-mounted/game.exe","args":"%command% \"${PROTON_DIR}/a b\"","migotoEnabled":true}});
    save_launch((home, &db), id, &valid)?;
    // 同一条保存入口既拒绝损坏的分词，也拒绝覆盖执行器管理的环境。
    for (launch, message) in [
        (json!({"args":"\"unfinished"}), "未闭合"),
        (json!({"args":"%command% '%command%'"}), "只能包含一个"),
        (json!({"env":[{"key":"WINEPREFIX","value":""}]}), "保留的名称"),
        (json!({"migotoEnabled":"true"}), "字段类型"),
    ] {
        let mut save = app(home);
        save.args(["ui-game-profile", "save", id]).env_remove("SSMT4_RUNTIME_NODE");
        let rejected = complete(&mut save, &[json!({"launch":launch})])?;
        assert!(!rejected.status.success());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains(message));
    }
    // 无效参数和无效布尔值都不得覆盖上一份已通过校验的配置。
    let stored = app(home).args(["ui-game-profile", "read", id]).output()?;
    assert!(stored.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&stored.stdout)?, valid);
    Ok(())
}
