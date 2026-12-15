//! 本机桌面验证白名单和进程归属，所有正文与事件都由临时子进程产生。
//! 不使用当前桌面的 HOME、真实游戏数据或现有套接字。

use super::*;

fn draft(args: &[&str]) -> Request {
    Request {
        arguments: args.iter().map(|word| (*word).into()).collect(),
        operation_id: None,
        display: None,
        game_events: false,
        progress: false,
        input: 0,
    }
}

#[test]
fn runtime_declarations_is_read_only_and_takes_no_arguments() {
    // 窗口只能在打开页面前读取宿主快照，不能让校验进程执行候选。
    assert_eq!(draft(&["runtime-declarations"]).validate().unwrap().max_input, 0);
    assert!(draft(&["runtime-declarations", "other"]).validate().is_err());
    assert!(draft(&["runtime-validate"]).validate().is_err());
    assert!(draft(&["runtime-snapshot"]).validate().is_err());
    // 只读投影被关闭时，用户仍可调用中央状态与回滚，不接受附加文件路径。
    assert!(draft(&["resource-update", "runtime-status"]).validate().is_ok());
    assert!(draft(&["resource-update", "runtime-rollback"]).validate().is_ok());
    assert!(draft(&["resource-update", "runtime-rollback", "/tmp/other"]).validate().is_err());
}

#[test]
fn only_electron_operations_and_flags_are_allowed() {
    assert!(draft(&["ui-minidump"]).validate().is_ok());
    assert!(draft(&["ui-minidump", "/tmp/other"]).validate().is_err());
    // 同一测试同时覆盖可用参数和明确不应由窗口启动的宿主操作。
    assert!(draft(&["ui-download-config", "set", "2", "20", "3", "0", "30"]).validate().is_ok());
    assert!(draft(&["ui-download-config", "set", "2", "20", "3", "0", "30", "system"]).validate().is_ok());
    assert!(draft(&["ui-download-config", "set", "2", "20", "3", "0", "30", "direct", "extra"]).validate().is_err());
    for action in ["patch", "preview", "paths", "loader-check", "migoto-check", "import-draft"] {
        let operation = draft(&["ui-game-profile", action, "game-id"]).validate().unwrap();
        assert!(!operation.game && operation.max_input == 8 * 1024 * 1024);
    }
    assert!(draft(&["game-runtime-worker", "launch", "/tmp"]).validate().is_err());
    let publisher = draft(&["ui-game-profile", "launch-publisher", "game-id", "9007199254740993"]).validate().unwrap();
    assert!(publisher.game && publisher.max_input == 0);
    assert!(draft(&["ui-storage", "set", "data", "/media/games dir"]).validate().is_ok());
    assert_eq!(draft(&["ui-preferences", "github-token", "save"]).validate().unwrap().max_input, 256);
    assert!(draft(&["ui-preferences", "includePrereleases", "false"]).validate().is_ok());
    assert!(draft(&["ui-version", "check-preview"]).validate().is_ok());
    for args in [
        &["desktop"][..],
        &["download-center-host"],
        &["log-writer"],
        &["ui-proton", "install", "proton-id"],
        &["db", "reset"],
        &["resource-update", "check-local-git", "/tmp", "HEAD"],
        &["ui-metadata", "apply"],
        &["ui-metadata", "migrate-volume", "x"],
        &["ui-game-profile", "save", "game-id"],
        &["ui-game-profile", "launch", "game", "/not/a/client-program"],
        &["ui-game-profile", "launch-publisher", "game", "/not/a/client-program"],
        &["ui-game-profile", "launch-publisher", "game", "01"],
        &["ui-game-profile", "launch-publisher", "game"],
        &["ui-preferences", "includePrereleases", "yes"],
        &["ui-version", "check-preview", "https://example.org/"],
    ] {
        assert!(draft(args).validate().is_err(), "{args:?}");
    }
    // 普通偏好助手不能继承游戏事件或任意客户端操作号。
    let mut preferences = draft(&["ui-preferences"]);
    preferences.game_events = true;
    assert!(preferences.validate().is_err());
    preferences.game_events = false;
    preferences.operation_id = Some("client-selected-env".into());
    assert!(preferences.validate().is_err());
}

#[test]
fn media_and_settings_accept_only_bounded_private_input() {
    // 窗口只传正文，媒体路径与未验证的代理不能插入参数列表。
    for (args, limit) in [
        (&["ui-game-media"][..], ssmt4_linux::MEDIA_REQUEST_LIMIT),
        (&["ui-game-profile", "edit", "game-id"][..], ssmt4_linux::PROFILE_EDIT_LIMIT),
        (&["ui-download-config", "save"][..], ssmt4_linux::download::DOWNLOAD_SETTINGS_LIMIT),
        (&["ui-migoto", "undeploy-retired"][..], 4096),
        (&["ui-mod-management", "undeploy-retired"][..], 4096),
    ] {
        let mut request = draft(args);
        request.input = limit;
        assert!(request.validate().is_ok());
        request.input += 1;
        assert!(request.validate().is_err());
        request.input = 0;
        request.arguments.push("unexpected".into());
        assert!(request.validate().is_err());
    }
}

#[test]
fn diagnostic_report_allows_only_the_exact_window_operations() {
    // 报告的路径来自受控调用；预览不使用正文，导出有独立字节上限。
    assert!(draft(&["ui-metadata", "diagnostic-report"]).validate().is_err());
    assert!(draft(&["ui-metadata", "export-report"]).validate().is_err());
    let mut preview = draft(&["ui-metadata", "diagnostic-preview"]);
    assert!(preview.validate().is_ok());
    preview.input = 1;
    assert!(preview.validate().is_err());

    let mut export = draft(&["ui-metadata", "diagnostic-save"]);
    export.input = ssmt4_linux::metadata::DIAGNOSTIC_EXPORT_INPUT_LIMIT;
    assert!(export.validate().is_ok());
    export.input += 1;
    assert!(export.validate().is_err());
    assert!(draft(&["ui-metadata", "diagnostic-save", "/tmp"]).validate().is_err());
    assert!(draft(&["ui-metadata", "diagnostic-preview", "--browser-unavailable"]).validate().is_err());
}

#[test]
fn maintenance_commands_accept_neither_arguments_nor_input() {
    // 校验和修补不能接收浏览器位置、原值或替代的选项。
    for action in ["safe-repair", "check-browser-offline"] {
        let mut request = draft(&["ui-metadata", action]);
        assert_eq!(request.validate().unwrap().max_input, 0);
        request.input = 1;
        assert!(request.validate().is_err());
        assert!(draft(&["ui-metadata", action, "--browser-unavailable"]).validate().is_err());
    }
}

#[test]
fn browser_source_check_is_only_for_the_window_owning_the_archive() {
    let session = Uuid::new_v4().to_string();
    // 报告和摘要保持不变，只改变窗口凭据，单独验证归属约束。
    let digest = "1".repeat(64);
    let report = "2".repeat(64);
    let mut target = draft(&["ui-metadata", "browser-source-target", &session, &digest, &report]);
    assert!(target.validate().is_ok());
    assert!(verify_browser_request(&target, Some(1777), Some(&session)).is_ok());
    assert!(verify_browser_request(&target, Some(1777), None).is_err());
    assert!(verify_browser_request(&target, Some(1777), Some("previous-session")).is_err());
    target.input = 1;
    assert!(target.validate().is_err());
    let mut result = draft(&["ui-metadata", "browser-source-result", &session, &digest, &report]);
    result.input = 16 * 1024 * 1024;
    assert!(result.validate().is_ok());
    result.input += 1;
    assert!(result.validate().is_err());
    assert!(draft(&["ui-metadata", "browser-source-result", &session, "http://127.0.0.1:1777", &report]).validate().is_err());
}

#[test]
fn game_evidence_repair_requires_one_game_job_and_report() {
    let report = "a".repeat(64);
    let request = |key: &str| draft(&["ui-metadata", "repair-game-evidence", key, &report]);
    // SQLite 正整数上限仍应能从业务参数无损传入；溢出或非规范十进制则拒绝。
    let max_job = request("fixture-game/9223372036854775807").validate().unwrap();
    assert_eq!(max_job.max_input, 0);
    for key in ["../fixture/2", "fixture/-1", "fixture/01", "fixture/9223372036854775808"] {
        let rejected = request(key).validate();
        assert!(rejected.is_err());
    }
    assert!(draft(&["ui-metadata", "repair-game-evidence", "fixture/2", "old"]).validate().is_err());
}

#[test]
fn check_permits_belong_only_to_the_interactive_helper() {
    // 离线标志不改变允许逐步许可的范围；批量检查不会等待窗口输入。
    for tail in [&[][..], &["--browser-unavailable"][..]] {
        let mut args = vec!["ui-metadata", "check-interactive"];
        args.extend(tail);
        let mut check = draft(&args);
        assert!(check.validate().unwrap().check);
        check.input = 1;
        assert!(check.validate().is_err(), "不接受预先上传的许可");
    }
    assert!(!draft(&["ui-metadata", "check"]).validate().unwrap().check);
    assert!(draft(&["ui-metadata", "check-interactive", "--apply"]).validate().is_err());
}

#[test]
fn desktop_records_require_the_current_origin_and_bounded_input() -> io::Result<()> {
    let session = Uuid::new_v4().to_string();
    // 正式书签和 Mod 偏好通过与启动观测相同的档案通道。窗口不能增加路径或选择其他来源。
    let mut data = draft(&["ui-metadata", "browser-data", &session, "file://"]);
    data.input = 16 * 1024 * 1024;
    assert!(data.validate().is_ok());
    verify_browser_request(&data, None, Some(&session))?;
    assert!(verify_browser_request(&data, Some(3100), Some(&session)).is_err());
    data.input += 1;
    assert!(data.validate().is_err());
    // 来源、会话和参数个数必须在接收正文之前完成匹配。
    assert!(draft(&["ui-metadata", "browser-data", "missing", "file://"]).validate().is_err());
    assert!(draft(&["ui-metadata", "browser-data", &session, "file://", "other"]).validate().is_err());
    Ok(())
}

#[test]
fn portable_settings_bridge_accepts_only_pathless_bounded_requests() {
    // 便携桌面通道使用同一上限，但都不接受客户端选择的真实文件路径。
    for action in ["portable-select", "portable-save", "portable-verify", "portable-queue"] {
        let mut operation = draft(&["ui-metadata", action]);
        operation.input = ssmt4_linux::metadata::PORTABLE_SETTINGS_INPUT_LIMIT;
        assert!(operation.validate().is_ok());
        operation.input += 1;
        assert!(operation.validate().is_err());
        assert!(draft(&["ui-metadata", action, "unmanaged-path"]).validate().is_err());
    }
    // 原生 CLI 回执含有私有正文，不能从普通窗口通道取得。
    for action in ["portable-preview", "portable-inspect", "portable-export", "portable-restore", "portable-readonly"] {
        assert!(draft(&["ui-metadata", action]).validate().is_err());
    }
}

#[test]
fn stale_capability_and_invalid_inputs_fail_closed() -> io::Result<()> {
    assert!(connect_window(Path::new("")).is_err());
    // 故意不用生产运行时：被拒绝的请求不能触发任何程序。
    let access = WindowAccess {
        port: None,
        profile: Path::new("/fixture"),
        database_ready: true,
        runtime_selection: Some("bundled:fixture"),
        browser_session: None,
    };
    let endpoint = with_service(access, |endpoint| {
        // 路径正确不足以通过认证，同一套接字也拒绝不同会话的凭据。
        let wrong = endpoint.with_file_name(Uuid::new_v4().simple().to_string());
        assert!(connect_window(&wrong).is_err());
        // 认证成功不表示正文也获准；过大的声明在读取正文前被拒绝。
        let mut save = draft(&["ui-preferences", "github-token", "save"]);
        save.input = 257;
        rejected_request(endpoint, &save)?;
        // 无开发端口的服务不能接受回环页面冒作当前来源。
        let session = Uuid::new_v4().to_string();
        let observation = draft(&["ui-metadata", "browser-window", &session, "http://127.0.0.1:1777", "start"]);
        rejected_request(endpoint, &observation)?;
        Ok(endpoint.to_owned())
    })?;
    // 关闭服务会释放套接字；保存的旧地址不能用于下一轮。
    assert!(connect_window(&endpoint).is_err());
    Ok(())
}

fn rejected_request(endpoint: &Path, draft: &Request) -> io::Result<()> {
    let mut client = connect_window(endpoint)?;
    send_request(&mut client, draft, &[])?;
    let count = client.read(&mut [0])?;
    // 应当由已连接的服务拒绝并关闭，而不是由客户端超时产生错误。
    assert_eq!(count, 0);
    Ok(())
}

#[test]
fn relays_input_distinct_outputs_game_events_and_status() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let (mut client, host) = client_pair()?;
    let stop = AtomicBool::new(false);
    // 保留跨多个管道缓冲区和消息帧的原始字节，包括 NUL。
    let payload = vec![0xd9; 128 * 1024];
    thread::scope(|scope| -> io::Result<()> {
        let worker =
            scope.spawn(|| relay::run((fixture(home.path(), "streams")?, relay::Input::Bytes(&payload)), (host, &stop), (true, true)));
        let channels = collect_frames(&mut client)?;
        worker.join().unwrap()?;
        // 末帧有真实 Unix wait 状态，不是固定的成功回执。
        assert!(channels[1].ends_with(&payload));
        assert_eq!(channels[2], b"diagnostics\0");
        assert_eq!(channels[3], b"game event\0");
        assert_eq!(channels[0], (23i32 << 8).to_be_bytes());
        Ok(())
    })
}

fn collect_frames(client: &mut UnixStream) -> io::Result<[Vec<u8>; 4]> {
    let mut channels: [Vec<u8>; 4] = Default::default();
    // 标签来自主机中继；把每个通道的所有分片按到达顺序拼回。
    loop {
        let (tag, data) = frame(client)?;
        channels[usize::from(tag)].extend_from_slice(&data);
        // 验证到状态帧为止，能发现转发器在子进程退出后漏掉的尾帧。
        if tag == 0 {
            return Ok(channels);
        }
    }
}

#[test]
fn disconnect_reaps_ordinary_helpers_without_killing_the_game() -> io::Result<()> {
    for game in [false, true] {
        verify_disconnected_child(game)?;
    }
    Ok(())
}

fn verify_disconnected_child(game: bool) -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let stop = AtomicBool::new(false);
    let (mut client, host) = client_pair()?;
    let pid = thread::scope(|scope| -> io::Result<u32> {
        let worker =
            scope.spawn(|| relay::run((fixture(home.path(), "lifetime")?, relay::Input::Bytes(&[])), (host, &stop), (game, false)));
        // 先等实际子进程报告身份，避免把尚未启动误当成已回收。
        let pid = fixture_pid(&mut client)?;
        // 普通助手使用客户端断线取消；游戏使用本轮关闭解除绑定。
        if game {
            stop.store(true, Ordering::Release);
        } else {
            drop(client);
        }
        worker.join().unwrap()?;
        Ok(pid)
    })?;
    let process = std::path::PathBuf::from(format!("/proc/{pid}"));
    // 两类请求共享连接协议，但只允许真正的游戏跨过窗口关闭继续运行。
    assert_eq!(process.is_dir(), game);
    if game {
        release_game(home.path(), &process)?;
    }
    Ok(())
}

fn fixture_pid(client: &mut UnixStream) -> io::Result<u32> {
    loop {
        let (_, output) = frame(client)?;
        let text = String::from_utf8_lossy(&output);
        // 子进程测试框架的普通 stdout 不算握手；只取实际夹具写入的 PID。
        let pid = text.split_once("fixture:").and_then(|(_, suffix)| suffix.lines().next()?.parse().ok());
        if let Some(pid) = pid {
            return Ok(pid);
        }
    }
}

fn release_game(home: &Path, process: &Path) -> io::Result<()> {
    // 主动让游戏夹具完成，再同时检查进程回收和业务侧的结束标记。
    let released = std::fs::write(home.join("release"), b"");
    released?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while process.is_dir() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!process.exists());
    assert!(home.join("finished").is_file());
    Ok(())
}

fn client_pair() -> io::Result<(UnixStream, UnixStream)> {
    // 设置真实连接的时限，让缺少回执的实现快速失败而不是锁住测试。
    let (client, host) = UnixStream::pair()?;
    client.set_read_timeout(Some(Duration::from_secs(3)))?;
    host.set_write_timeout(Some(STALL))?;
    Ok((client, host))
}

fn frame(client: &mut UnixStream) -> io::Result<(u8, Vec<u8>)> {
    // 用相同的帧格式验证内容，不依赖 stdout 恰好在某个系统调用返回完整消息。
    let mut header = [0; 3];
    client.read_exact(&mut header)?;
    let mut payload = vec![0; u16::from_be_bytes([header[1], header[2]]) as usize];
    client.read_exact(&mut payload)?;
    Ok((header[0], payload))
}

fn fixture(home: &Path, mode: &str) -> io::Result<Command> {
    let mut command = Command::new(env::current_exe()?);
    // 直接运行当前测试二进制，仅允许明确的夹具入口和独立 HOME。
    command.env_clear().env("HOME", home).env("SSMT4_BUSINESS_TEST_FIXTURE", mode).args([
        "--exact",
        "desktop::business::tests::child_fixture",
        "--ignored",
        "--nocapture",
    ]);
    Ok(command)
}

#[test]
#[ignore = "subprocess fixture"]
fn child_fixture() -> io::Result<()> {
    match env::var("SSMT4_BUSINESS_TEST_FIXTURE").as_deref() {
        Ok("streams") => fixture_streams(),
        Ok("lifetime") => fixture_lifetime(),
        _ => Ok(()),
    }
}

fn fixture_streams() -> io::Result<()> {
    // 游戏事件不走错误流；三个通道分别包含可区分的原始内容。
    assert_eq!(env::var(GAME_EVENTS).as_deref(), Ok("3"));
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    let mut out = io::stdout().lock();
    out.write_all(&input)?;
    out.flush()?;
    io::stderr().write_all(b"diagnostics\0")?;
    relay::window_events()?.write_all(b"game event\0")?;
    std::process::exit(23);
}

fn fixture_lifetime() -> io::Result<()> {
    let home = std::path::PathBuf::from(env::var_os("HOME").unwrap());
    println!("fixture:{}", std::process::id());
    // 即使测试端异常结束，独立游戏进程也不会无限等待释放标记。
    let deadline = Instant::now() + Duration::from_secs(5);
    while !home.join("release").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    let finished = std::fs::write(home.join("finished"), b"");
    finished.map_err(|error| io::Error::new(error.kind(), format!("无法标记夹具进程已结束：{error}")))
}
