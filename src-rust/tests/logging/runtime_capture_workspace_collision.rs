//! 通过真实桌面助手提交合法重名安装；被挡住的是 Mod 操作，不是游戏本身。
use super::{
    deployment::{dx12_deployment, pinned_dx12_fixture},
    *,
};
use std::os::unix::fs::MetadataExt;

const OP: &str = "c07649cc-e29c-40ab-95d9-163b56cc73b2";
const PLAYER: &[u8] = b"[TextureOverrideKeep]\nhash = 12345678\n";

fn conflict(home: &Path, args: &[&str], payload: &[Value]) -> TestResult {
    // 错误必须由真实 IPC 回传并保留操作号；单看非零退出会掩盖环境故障。
    let mut cmd = app(home);
    cmd.args(args).env("SSMT4_NATIVE_LOG_PIPE", "1").env("SSMT4_OPERATION_ID", OP);
    let out = complete(&mut cmd, payload)?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "unexpected success for {args:?}");
    assert!(
        stderr
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|v| { v["kind"] == "businessError" && v["errorCode"] == "MOD_WORKSPACE_BODY_CONFLICT" && v["operationId"] == OP }),
        "{args:?}: {stderr}"
    );
    Ok(())
}

fn save_profile(home: &Path, profile: &Value) -> TestResult {
    let out = profile_reply(home, "save", profile)?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    Ok(())
}

#[test]
fn migoto_conflicting_body_survives_deploy_check_preview_and_launch() -> TestResult {
    let home = tempfile::tempdir()?;
    let home = home.path();
    let (paths, db) = storage(home)?;
    let data = active_path(&paths, "data")?;
    register_source(data, &db)?;
    install(data, &db, ENTRY)?;
    // 先提供有效的发行缓存，让失败只能归因于部署位置冲突。
    pinned_dx12_fixture(data, &db)?;
    let task = data.join("Game/41");
    let on = complete(app(home).args(["ui-migoto", "save"]), &[json!({"enabled":true})])?;
    assert!(on.status.success(), "{}", String::from_utf8_lossy(&on.stderr));
    // 入口及伪装成 Mod 的 INI 都是本体文件，而不是工作区资源。
    fixture_file(&task.join("Body/keep.ini"), PLAYER)?;
    executable(&task.join("Body").join(ENTRY), "#!/bin/sh\nprintf 'ran normally' > ordinary-started\n")?;
    let mut previous = "Body";
    for (folder, modes) in [("Mods", &["dx11"][..]), ("Mod", &["dx11"]), ("ShaderFixes", &["dx11"]), ("ModDX12", &["dx12", "zzmidx12"])] {
        let body = task.join(folder);
        let moved = fs::rename(task.join(previous), &body);
        moved?;
        db.execute("UPDATE game_installations SET folder=?1,channel='public' WHERE game_id=?2", (folder, GAME))?;
        receipt(&task, (folder, "public"), ENTRY)?;
        // 目录身份在重命名前后相同，不能误把已登记本体认成新工作区。
        let identity = body.metadata()?.ino();
        for &mode in modes {
            assert_mode_conflict(home, mode)?;
        }
        assert_eq!(body.metadata()?.ino(), identity);
        let retained = fs::read(body.join("keep.ini"))?;
        assert_eq!(retained, PLAYER);
        // 被拒绝的尝试不能遗留私有 Mod 目录或新的部署痕迹。
        assert!(!task.join(".Mod").try_exists()?);
        assert!(!data.join("3DMigoto/41").try_exists()?);
        if folder == "Mods" {
            // ProjectBunny 读 ModDX12，不使用旧 Mods，不能因别的模式冲突误挡它。
            let deploy = dx12_deployment(home, "deploy", ("41", "dx12"))?;
            assert!(deploy.status.success(), "{}", String::from_utf8_lossy(&deploy.stderr));
            let removed = dx12_deployment(home, "undeploy", ("41", "dx12"))?;
            assert!(removed.status.success(), "{}", String::from_utf8_lossy(&removed.stderr));
            assert!(!task.join("Mod").try_exists()?);
        }
        previous = folder;
    }
    assert!(!data.join("3DMigoto/dx12/41/dx12").try_exists()?);
    // 关闭 Mod 后仍启动原登记的游戏，而不是隔离路径中的替代程序。
    let profile = json!({"runtime":{"mode":"native"},"launch":{"migotoEnabled":false,"cwd":home}});
    save_profile(home, &profile)?;
    let preview = profile_reply(home, "preview", &profile)?;
    assert!(preview.status.success(), "{}", String::from_utf8_lossy(&preview.stderr));
    assert!(String::from_utf8_lossy(&preview.stdout).contains(ENTRY));
    if supports_user_sessions() {
        // 真正启动依赖用户会话；此前的冲突保护不依赖当前主机提供该能力。
        let launched = app(home).args(["ui-game-profile", "launch", GAME]).output()?;
        assert!(launched.status.success(), "{}", String::from_utf8_lossy(&launched.stderr));
        let started = fs::read(home.join("ordinary-started"))?;
        assert_eq!(started, b"ran normally");
        eprintln!("已实际运行无 Mod 的本机测试游戏");
    }
    let retained = fs::read(task.join("ModDX12/keep.ini"))?;
    assert_eq!(retained, PLAYER);
    Ok(())
}

fn assert_mode_conflict(home: &Path, mode: &str) -> TestResult {
    let profile = json!({"launch":{"migotoEnabled":true,"migotoMode":mode}});
    save_profile(home, &profile)?;
    // 预检、预览、实际启动与部署必须对同一份保存后的模式作同一判定。
    for action in ["migoto-check", "preview"] {
        conflict(home, &["ui-game-profile", action, GAME], std::slice::from_ref(&profile))?;
    }
    conflict(home, &["ui-game-profile", "launch", GAME], &[])?;
    let deploy = json!({"importer":"zzmi","taskId":"41","mode":mode,"packages":{"library":"","importer":""}});
    conflict(home, &["ui-migoto", "deploy"], &[deploy])
}
