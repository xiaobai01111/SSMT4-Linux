//! 原生登记只消费当前游戏已保存的模式，不能借入口后缀推导或修改模式。

use super::*;
use std::os::unix::fs::PermissionsExt;

fn save_runtime(f: &Fixture, runtime: Value) -> Test {
    let document = json!({ "runtime": runtime }).to_string();
    // 直接使用正式表，构造旧数据以及界面无法保存的非法值。
    let written = f.db.execute("INSERT OR REPLACE INTO game_launch_profiles VALUES(?1,?2)", params![GAME, document])?;
    assert_eq!(written, 1);
    Ok(())
}

#[test]
fn only_explicit_native_mode_accepts_an_executable_without_suffix() -> Test {
    isolated("native::only_explicit_native_mode_accepts_an_executable_without_suffix", |home| {
        let mut fixture = Fixture::new()?;
        let root = external_game(home)?;
        let entry = "Client/Bin/Game";
        let path = root.join(entry);
        write_fixture(&path, b"sample")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        // 未保存、旧配置和显式无效值均不能靠文件执行位自行获得原生权限。
        let mismatch = "GAME_IMPORT_RUNTIME_MISMATCH";
        assert_issue(fixture.bind(&root, entry, None), mismatch);
        save_runtime(&fixture, json!({}))?;
        assert_issue(fixture.bind(&root, entry, None), mismatch);
        // 无效值同时拒绝原生程序和可读的 Windows 程序，避免降级成缺省值。
        for mode in [json!("unsupported"), json!(null), json!(true)] {
            save_runtime(&fixture, json!({"mode": mode}))?;
            assert_issue(fixture.bind(&root, ENTRY, None), mismatch);
            assert_issue(fixture.bind(&root, entry, None), mismatch);
        }
        assert!(lookup(&fixture.db, GAME)?.is_none());
        save_runtime(&fixture, json!({"mode": "native"}))?;
        // 即便看起来是 Windows 入口，原生模式也要求可执行。
        assert_issue(fixture.bind(&root, ENTRY, None), "GAME_IMPORT_ACCESS_DENIED");
        fixture.bind(&root, entry, None)?;
        let binding = fixture.binding()?;
        // 工作区只保存映射路径，启动助手额外收到主机核实过的原根。
        assert_issue(binding.launch_target(RuntimeMode::Proton), mismatch);
        assert_eq!(binding.launch_target(RuntimeMode::Native)?["importRoot"], json!(root));
        Ok(())
    })
}

fn bind_launcher(f: &mut Fixture, root: &Path) -> io::Result<()> {
    let launcher = PrefixLauncher { name: "示例启动器".into(), path: "Publisher.exe".into() };
    let spec = Spec {
        game: GAME,
        folder: FOLDER,
        root,
        channel: "official",
        entry: ENTRY,
        explicit_entry: true,
        launcher: Some(&launcher),
        associated: None,
    };
    bind(&mut f.db, &f.cache, spec)
}

#[test]
fn prefix_launcher_never_becomes_an_independent_native_game() -> Test {
    isolated("native::prefix_launcher_never_becomes_an_independent_native_game", |home| {
        let mut fixture = Fixture::new()?;
        let root = external_game(home)?;
        // 赋予执行位，确保拒绝出自渠道策略而非文件权限。
        fs::set_permissions(root.join(ENTRY), fs::Permissions::from_mode(0o700))?;
        save_runtime(&fixture, json!({"mode": "native"}))?;
        let mismatch = "GAME_IMPORT_RUNTIME_MISMATCH";
        assert_issue(bind_launcher(&mut fixture, &root), mismatch);
        assert!(lookup(&fixture.db, GAME)?.is_none());
        // 合法的历史绑定仍能用原 Proton 策略，切换草稿也不能择机绕过启动器。
        save_runtime(&fixture, json!({}))?;
        bind_launcher(&mut fixture, &root)?;
        let binding = fixture.binding()?;
        assert!(binding.launch_target(RuntimeMode::Proton)?["prefixLauncher"].is_object());
        assert_issue(binding.launch_target(RuntimeMode::Native), mismatch);
        assert_eq!(binding.status(RuntimeMode::Native)?.state, ImportState::RuntimeMismatch);
        Ok(())
    })
}
