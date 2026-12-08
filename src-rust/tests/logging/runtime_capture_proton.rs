//! 通过实际 UMU 参数入口的本地夹具核对交付与组件自报，不需要 GPU、Proton 或玩家游戏。
use super::*;

const GAME: &str = "runtime-proton-test";
// 使用专用合成游戏 ID，不能命中真实游戏的启动策略或已保存的运行环境。
// 注册表准备也使用 UMU，但它不是游戏，夹具不能为这个调用生成 Proton 头部或版本自报。
// 头部通过 Proton 文件交付，组件诊断通过标准流交付；两者都要经过归一化。
const UMU: &str = r#"#!/usr/bin/python3
import os, sys
from pathlib import Path
if sys.argv[1].endswith('reg.exe'): sys.exit(0)
args = sys.argv[1:]
assert args[1:] == ['--token', 'test-private-argv', '-windowed', '--title', 'Shader Cache', '-dx12']
assert os.environ['DXVK_LOG_LEVEL'] == 'info'
assert os.environ['FIXTURE_TOKEN'] == 'test-private-env'
assert os.environ['FIXTURE_MODE'] == '1'
assert os.environ['FIXTURE_EMPTY'] == ''
header = ['======================', 'Proton: 1794582524 Proton-11.0', 'SteamGameId: 42',
          'Command: ' + repr(args), 'Effective WINEDEBUG: ' + os.environ['WINEDEBUG'],
          'Effective WINEDLLOVERRIDES: ' + os.environ['WINEDLLOVERRIDES'], '======================']
Path(os.environ['PROTON_LOG_DIR'], 'steam-42.log').write_text('\n'.join(header) + '\n')
print('info:  DXVK: v3.1.1')
print('170999.312:0a38:0a3c:info:vkd3d-proton:vkd3d_instance_init: vkd3d-proton - applicationVersion: 2.14.1.')
print('Proton: Error: fixture diagnostic', file=sys.stderr)
# 路径和组件的诊断是结构化证据；其它模拟回显应只保留来源和类别。
print('info:  DXVK: Loading /fixture/Shader Cache/dxvk.cache')
print('[Vulkan Loader] INFO: Opening /fixture/Driver 1/gpu_icd.json')
print(r'0a3c:warn:module:load Loaded C:\Windows\System32\dxgi.dll')
print('0a3c:info:vkd3d-proton:vkd3d_instance_init: Loaded /fixture/Vulkan Driver/libvulkan.so')
print('Proton: Environment: HIDDEN_SETTING=fixture-env-dont-publish')
print('Proton: Cookie: game_session=fixture-cookie-dont-publish')
print('Proton: Actual token value was ' + os.environ['FIXTURE_TOKEN'])
print('fixture-bare-runtime-value')
"#;

// 安装选择和组件回显是两份证据，故意让版本文件的名字不同于运行时自报。
// 入参中空值、重复空格和敏感值仍要原样到达游戏，只有记录端可以归一化。
fn profile(home: &Path, exe: &Path) -> Value {
    json!({"launch":{"executable":exe,"prefix":home,"args":"--token test-private-argv -windowed --title 'Shader Cache'",
        "env":[{"key":"DXVK_LOG_LEVEL","value":"info"},{"key":"FIXTURE_TOKEN","value":"test-private-env"},
          {"key":"FIXTURE_MODE","value":"1"},{"key":"FIXTURE_EMPTY","value":""}]},
        "runtime":{"steamAppId":"42","proton":{"version":"custom","directory":home,"log":true,
        "wineDebug":"warn+seh","dllOverrides":"sample=n,b"},"vkd3d":{"forceDx12":true}}})
}

fn create_tool(home: &Path, umu: &str) -> TestResult {
    executable(&home.join("umu-run"), umu)?;
    executable(&home.join("proton"), "#!/bin/sh\n# WINEDEBUG\n")?;
    fixture_file(&home.join("toolmanifest.vdf"), "")?;
    fixture_file(&home.join("version"), "1794582524 GE-Proton11-1")?;
    Ok(())
}

fn app_with_umu(home: &Path) -> io::Result<Command> {
    // 仅覆盖 UMU 入口；继承其余 PATH 以保留系统工具的真实解析路径。
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(home.to_owned()).chain(std::env::split_paths(&inherited));
    let mut command = app(home);
    command.env("PATH", std::env::join_paths(paths).map_err(io::Error::other)?);
    Ok(command)
}

fn create_game(home: &Path, db: &Connection) -> TestResult {
    create_tool(home, UMU)?;
    fixture_file(&home.join("Fixture Game.exe"), "")?;
    let profile = profile(home, &home.join("Fixture Game.exe"));
    save_launch((home, db), GAME, &profile)
}

#[test]
fn proton_and_graphics_report_into_the_global_text_log() -> TestResult {
    if !supports_user_sessions() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    create_game(home, &db)?;
    // PATH 中的 UMU 夹具自行验证 argv 与环境；非零退出不能被日志掩盖。
    let result = app_with_umu(home)?.args(["ui-game-profile", "launch", GAME]).output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let saved = find_log(home, "INFO [runtime.proton.launch] Proton: 1794582524 Proton-11.0")?;
    // 终端与落盘使用宿主发布的同一条单行文本。
    assert_eq!(saved.as_bytes(), result.stderr);
    for message in [
        "INFO [graphics.dxvk] info:  DXVK: v3.1.1",
        "INFO [graphics.vkd3d]",
        "2.14.1",
        "ERROR [runtime.proton] [REDACTED]",
        "INFO [runtime.proton.launch] Proton: 1794582524 Proton-11.0",
        "INFO [runtime.proton.launch] Proton 启动自报：command match",
        "INFO [runtime.proton.launch] Proton 启动自报：WINEDEBUG match",
        "INFO [runtime.proton.launch] Proton 启动自报：WINEDLLOVERRIDES match",
        "INFO [graphics.dxvk] info:  DXVK: Loading /fixture/Shader Cache/dxvk.cache",
        "INFO [graphics.vulkan.loader] [Vulkan Loader] INFO: Opening /fixture/Driver 1/gpu_icd.json",
        r"WARNING [runtime.wine.dll] 0a3c:warn:module:load Loaded C:\Windows\System32\dxgi.dll",
        "INFO [graphics.vkd3d] 0a3c:info:vkd3d-proton:vkd3d_instance_init: Loaded /fixture/Vulkan Driver/libvulkan.so",
        "INFO [runtime.proton] [REDACTED]",
        "INFO [application.stdout] [REDACTED]",
    ] {
        assert!(saved.contains(message), "缺少 {message}：{saved}");
    }
    // 断言落盘正文，不依赖私有协议中不会展示的字段。
    assert!(
        saved.lines().any(|line| line.contains("INFO [application.launch] argv[")
            && line.contains(r#"[REDACTED] [REDACTED] "-windowed" "--title" "Shader Cache" "-dx12""#)),
        "{saved}"
    );
    // 空值与未设置不同，启动快照必须保留显式赋空的环境变量。
    for assignment in [r#"FIXTURE_MODE="1""#, r#"FIXTURE_EMPTY="""#, "[REDACTED]=[REDACTED]", r#"WINEDLLOVERRIDES="sample=n,b""#] {
        assert!(
            saved.lines().any(|line| line.contains("INFO [application.launch] env[") && line.contains(assignment)),
            "缺少 {assignment}：{saved}"
        );
    }
    for private in [
        "test-private-argv",
        "test-private-env",
        "fixture-env-dont-publish",
        "fixture-cookie-dont-publish",
        "fixture-bare-runtime-value",
        "fixture diagnostic",
    ] {
        assert!(!saved.contains(private), "{saved}");
    }
    Ok(())
}

#[test]
fn different_games_compete_for_the_same_live_prefix() -> TestResult {
    if !supports_user_sessions() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    let owner = "prefix-owner";
    let contender = "prefix-contender";
    let exe = home.join("shared.exe");
    fixture_file(&exe, "")?;
    // 注册表命令和游戏各有同步点，用于验证被锁拒绝的会话没有副作用。
    create_tool(
        home,
        "#!/bin/sh\ncase $1 in *reg.exe) : > registry.ready; exit 0;; esac\n: > game.ready\nn=0\nwhile [ -e hold ]; do n=$((n+1)); [ \"$n\" -lt 600 ] || exit 43; sleep .02; done\n",
    )?;
    for id in [owner, contender] {
        let cwd = home.join(id);
        fs::create_dir(&cwd)?;
        let mut settings = profile(home, &exe);
        // 只改工作目录；两个不同资源编号仍指向同一个 Wine 容器。
        settings["launch"]["cwd"] = json!(cwd);
        save_launch((home, &db), id, &settings)?;
    }

    // 工作目录不同，Prefix 相同；注册表标记可以区分锁拒绝与夹具调用失败。
    let hold = home.join(owner).join("hold");
    fixture_file(&hold, b"")?;
    let first = app_with_umu(home)?.args(["ui-game-profile", "launch", owner]).spawn()?;
    wait_for(&home.join(owner).join("game.ready"))?;
    assert!(home.join(owner).join("registry.ready").try_exists()?);
    let launch_contender = || app_with_umu(home)?.args(["ui-game-profile", "launch", contender]).output();
    // 首次竞争失败不应影响后续使用相同容器。
    assert_launch_busy(launch_contender()?);
    let registry = home.join(contender).join("registry.ready");
    assert!(!registry.try_exists()?);

    fs::remove_file(hold)?;
    // 主程序自行退出，校验正常结束也会释放 Prefix，而不仅是强制停止。
    let first = first.wait_with_output()?;
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let second = launch_contender()?;
    assert!(second.status.success(), "{}", String::from_utf8_lossy(&second.stderr));
    assert!(registry.try_exists()?);
    assert!(home.join(contender).join("game.ready").try_exists()?);
    Ok(())
}
