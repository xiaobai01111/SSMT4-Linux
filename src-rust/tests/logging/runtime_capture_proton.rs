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
assert 'VKD3D_FEATURE_LEVEL' not in os.environ
header = ['======================', 'Proton: 1794582524 Proton-11.0', 'SteamGameId: 42',
          'Command: ' + repr(args), 'Effective WINEDEBUG: ' + os.environ['WINEDEBUG'],
          'Effective WINEDLLOVERRIDES: ' + os.environ['WINEDLLOVERRIDES'], '======================']
Path(os.environ['PROTON_LOG_DIR'], 'steam-42.log').write_text('\n'.join(header) + '\n')
print('info:  DXVK: v3.1.1')
print('170999.312:0a38:0a3c:info:vkd3d-proton:vkd3d_instance_init: vkd3d-proton - applicationVersion: 2.14.1.')
print('Proton: Error: RuntimeError: fixture diagnostic', file=sys.stderr)
# 组件自报与普通正文都必须保留。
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
// 显式空值、带空格的参数以及凭据形状的值都应原样到达游戏。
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
    let result = app_with_umu(home)?
        .env_remove("VKD3D_FEATURE_LEVEL")
        .env("FIXTURE_HOST_ONLY", "not-part-of-the-launch-snapshot")
        .args(["ui-game-profile", "launch", GAME])
        .output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let saved = find_log(home, "INFO [runtime.proton.launch] Proton: 1794582524 Proton-11.0")?;
    // 终端与落盘使用宿主发布的同一条单行文本。
    assert_eq!(saved.as_bytes(), result.stderr);
    for message in [
        "INFO [graphics.dxvk] info:  DXVK: v3.1.1",
        "INFO [graphics.vkd3d] 170999.312:0a38:0a3c:info:vkd3d-proton:vkd3d_instance_init: vkd3d-proton - applicationVersion: 2.14.1.",
        "ERROR [runtime.proton] Proton: Error: RuntimeError: fixture diagnostic",
        "INFO [runtime.proton.launch] Proton: 1794582524 Proton-11.0",
        "INFO [application.native] SteamGameId: 42",
        "INFO [runtime.proton.launch] Proton 启动自报：WINEDEBUG match：Effective WINEDEBUG: warn+seh",
        "INFO [runtime.proton.launch] Proton 启动自报：WINEDLLOVERRIDES match：Effective WINEDLLOVERRIDES: sample=n,b",
        "INFO [graphics.dxvk] info:  DXVK: Loading /fixture/Shader Cache/dxvk.cache",
        "INFO [graphics.vulkan.loader] [Vulkan Loader] INFO: Opening /fixture/Driver 1/gpu_icd.json",
        r"WARNING [runtime.wine.dll] 0a3c:warn:module:load Loaded C:\Windows\System32\dxgi.dll",
        "INFO [graphics.vkd3d] 0a3c:info:vkd3d-proton:vkd3d_instance_init: Loaded /fixture/Vulkan Driver/libvulkan.so",
        "INFO [runtime.proton] Proton: Environment: HIDDEN_SETTING=fixture-env-dont-publish",
        "INFO [runtime.proton] Proton: Cookie: game_session=fixture-cookie-dont-publish",
        "INFO [runtime.proton] Proton: Actual token value was test-private-env",
        "INFO [application.stdout] fixture-bare-runtime-value",
    ] {
        assert!(saved.contains(message), "缺少 {message}：{saved}");
    }
    let mut commands = saved.lines().filter(|line| line.contains("Command: ["));
    let command = commands.next().expect("缺少 Proton 命令自报");
    assert!(commands.next().is_none(), "{saved}");
    assert!(command.contains("INFO [runtime.proton.launch] Proton 启动自报：command match：Command: ["), "{command}");
    assert!(command.ends_with(", '--token', 'test-private-argv', '-windowed', '--title', 'Shader Cache', '-dx12']"), "{command}");
    // 断言落盘正文，不依赖私有协议中不会展示的字段。
    assert!(
        saved.lines().any(|line| line.contains("INFO [application.launch] argv[")
            && line.contains(r#""--token" "test-private-argv" "-windowed" "--title" "Shader Cache" "-dx12""#)),
        "{saved}"
    );
    // 空值与未设置不同，启动快照必须保留显式赋空的环境变量。
    for assignment in [
        r#"FIXTURE_MODE="1""#,
        r#"FIXTURE_EMPTY="""#,
        r#"FIXTURE_TOKEN="test-private-env""#,
        r#"WINEDLLOVERRIDES="sample=n,b""#,
        "VKD3D_FEATURE_LEVEL=[MISSING]",
    ] {
        assert!(
            saved.lines().any(|line| line.contains("INFO [application.launch] env[") && line.contains(assignment)),
            "缺少 {assignment}：{saved}"
        );
    }
    assert!(!saved.contains("FIXTURE_HOST_ONLY"), "{saved}");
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

#[test]
fn direct_proton_uses_one_private_tool_until_post_script_finishes() -> TestResult {
    if !supports_user_sessions() {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let (_, db) = storage(home)?;
    // 兼容层和前缀使用不同的根，防止工具树递归复制自己的暂存目录。
    let tool = home.join("tool");
    let wine = tool.join("files/lib/wine");
    // Wine 原件和翻译层使用不同内容，方便观察停用时的选择。
    let layer = wine.join("vkd3d-proton/x86_64-windows");
    fs::create_dir_all(&layer)?;
    fs::create_dir(wine.join("x86_64-windows"))?;
    fixture_file(&wine.join("x86_64-windows/d3d12.dll"), "wine")?;
    fixture_file(&layer.join("d3d12.dll"), "original")?;
    fixture_file(&tool.join("toolmanifest.vdf"), "")?;
    let game = home.join("game.exe");
    fixture_file(&game, "")?;
    // 用普通脚本同时观察注册表命令和游戏命令收到的兼容层，不执行 Windows 文件。
    executable(
        &tool.join("proton"),
        r#"#!/bin/sh
set -eu
test "$0" = "$PROTONPATH/proton"
test "$(cat "$PROTONPATH/files/lib/wine/vkd3d-proton/x86_64-windows/d3d12.dll")" = wine
echo "$PROTONPATH" >> "$WINEPREFIX/seen"
"#,
    )?;
    // 交给后置脚本的路径必须仍然可执行。
    let post = home.join("post.sh");
    executable(&post, "#!/bin/sh\nset -eu\ntest -x \"$PROTONPATH/proton\"\necho \"$PROTONPATH\" >> \"$WINEPREFIX/seen\"\n")?;
    let profile = json!({"launch":{"executable":game,"cwd":home,"prefix":home,"postScript":post},
        "runtime":{"proton":{"version":"custom","directory":tool,"pressureVessel":false},
                   "dxvk":{"version":"bundled"},"vkd3d":{"version":"disabled"}}});
    save_launch((home, &db), GAME, &profile)?;
    let output = app(home).args(["ui-game-profile", "launch", GAME]).output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    // 同一私有树一直保留到后置脚本退出，宿主返回后必须回收。
    let seen = fs::read_to_string(home.join("seen"))?;
    let calls = seen.lines().collect::<Vec<_>>();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|path| *path == calls[0]));
    assert!(!Path::new(calls[0]).try_exists()?);
    // 共享工具里的原件不受复制或会话清理影响。
    let retained = fs::read_to_string(layer.join("d3d12.dll"))?;
    assert_eq!(retained, "original");
    Ok(())
}
