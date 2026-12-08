//! 真实入口不得从活动任务号、成功历史或部署目录内的一份清单推断删除权。

use super::*;
use rustix::fs::{FlockOperation, flock};
use std::os::unix::fs::symlink;

#[path = "runtime_capture_migoto_import.rs"]
mod imported;

fn install(db: &Connection, id: &str, job: i64) -> TestResult {
    let sql = "INSERT INTO game_installations
        (game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
        VALUES (?1,?2,'body','test','test','1','game.exe',printf('%064d',0))";
    let inserted = db.execute(sql, rusqlite::params![id, job])?;
    assert_eq!(inserted, 1);
    Ok(())
}

fn stage(data: &Path, job: &str) -> io::Result<PathBuf> {
    let task = data.join("3DMigoto").join(job);
    // 夹具使用实际任务布局，DLL 和 INI 与用户文件位于不同根目录。
    let importer = task.join("Importer");
    fs::create_dir_all(&importer)?;
    fixture_file(&importer.join("d3d11.dll"), b"deployed DLL")?;
    fixture_file(&importer.join("d3dx.ini"), b"deployed INI")?;
    // 源包与游戏的用户文件都不属于部署，即使导入器持有目录链接。
    for name in ["Mods", "ShaderFixes"] {
        let user = data.join("Game").join(job).join(name);
        fs::create_dir_all(&user)?;
        fixture_file(&user.join("keep.ini"), b"user data")?;
        symlink(user, importer.join(name))?;
    }
    Ok(task)
}

fn switch(home: &Path, game: Option<&str>, enabled: bool) -> io::Result<Output> {
    // 两个开关都和桌面一样从标准输入提交 JSON，不直接改数据库。
    let mut command = app(home);
    let payload = match game {
        Some(id) => {
            command.args(["ui-game-profile", "save", id]);
            json!({"launch":{"migotoEnabled":enabled}})
        }
        None => {
            command.args(["ui-migoto", "save"]);
            json!({"enabled":enabled})
        }
    };
    complete(&mut command, &[payload])
}

#[test]
fn migoto_disable_preserves_unverified_deployments() -> TestResult {
    let home = tempfile::tempdir()?;
    let (paths, db) = storage(home.path())?;
    let data = active_path(&paths, "data")?;
    install(&db, "first", 41)?;
    install(&db, "second", 42)?;
    // 旧任务即使有成功安装历史，也没有部署文件的删除权。
    let history = db.execute("INSERT INTO install_history VALUES (40,'game','first','complete','first',NULL,NULL)", []);
    history?;
    let historical = stage(data, "40")?;
    let first = stage(data, "41")?;
    let unrelated = stage(data, "99")?;
    // 先分别打开两个游戏开关，清理拒绝必须保留此前各自的已保存状态。
    for (game, enabled) in [(None, true), (Some("first"), true), (Some("second"), true)] {
        let output = switch(home.path(), game, enabled)?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    // 首次 Mod 启动可能先拿到租约、还没有目录；两个开关都不能越过这次启动。
    let lease = fs::File::create(data.join("Game/.use-second"))?;
    flock(&lease, FlockOperation::NonBlockingLockExclusive)?;
    for game in [None, Some("second")] {
        assert_launch_busy(switch(home.path(), game, false)?);
    }
    assert!(first.is_dir());
    drop(lease);
    // 除了未登记的用户内容，同名部署和无法解析的模式回执也必须保留。
    // 不同任务和不同模式均需保全；一次拒绝不能仅保住命中的那一个目录。
    let second = stage(data, "42")?;
    let first_dx12 = data.join("3DMigoto/dx12/41/dx12");
    let second_dx12 = data.join("3DMigoto/dx12/42/wwmi-dx12");
    for deployment in [&first_dx12, &second_dx12] {
        fs::create_dir_all(deployment)?;
        fixture_file(&deployment.join("deployment.json"), b"mode deployment")?;
    }
    for game in [Some("first"), None] {
        let output = switch(home.path(), game, false)?;
        assert_kept(&output);
        assert!(historical.exists() && first.exists() && second.exists() && unrelated.exists());
        assert!(first_dx12.exists() && second_dx12.exists());
    }
    let enabled: bool = db.query_row("SELECT enabled FROM migoto_global", [], |r| r.get(0))?;
    assert!(enabled);
    let enabled_query = "SELECT json_extract(profile,'$.launch.migotoEnabled') FROM game_launch_profiles WHERE game_id='first'";
    let first_enabled: bool = db.query_row(enabled_query, [], |r| r.get(0))?;
    assert!(first_enabled);
    assert_original_user_mods(data)?;
    Ok(())
}

fn assert_original_user_mods(data: &Path) -> TestResult {
    // 断言保留的是原始内容，而不仅是两个目录名。
    for job in ["40", "41", "42"] {
        for name in ["Mods", "ShaderFixes"] {
            let file = data.join("Game").join(job).join(name).join("keep.ini");
            let retained = fs::read(file)?;
            assert_eq!(retained, b"user data");
        }
    }
    Ok(())
}

fn assert_kept(output: &Output) {
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && message.contains("已保留文件"), "{message}");
}

// 取消操作按当前游戏任务定位；即使旧任务编号和缓存也存在，不能一并清除。
#[test]
fn migoto_explicit_undeploy_never_adopts_a_legacy_receipt() -> TestResult {
    let home = tempfile::tempdir()?;
    let (paths, db) = storage(home.path())?;
    let data = active_path(&paths, "data")?;
    install(&db, "first", 41)?;
    // 当前绑定单独登记；同一任务的旧部署路径不由页面传入。
    let source = data.join("resource/3DMigoto");
    fs::create_dir_all(&source)?;
    fixture_file(
        &source.join("sources.toml"),
        br#"
        version = 2
        [[sources]]
        id = "example"
        name = "Example"
        game_id = "first"
        provider = "github_releases"
        repo = "example/game"
        [sources.assets]
        x86_64 = ["PACKAGE-{tag}.zip"]
    "#,
    )?;
    let task = stage(data, "41")?;
    let older = stage(data, "40")?;
    let library = data.join("3DMigoto/packages/xxmi-libs/v1/files");
    fs::create_dir_all(&library)?;
    fixture_file(&library.join("d3d11.dll"), b"downloaded copy")?;
    fixture_file(&task.join("deployment.json"), br#"{"packages":{"library":"v1","importer":"v2"}}"#)?;
    // 允许先部署再打开游戏开关；再次保存仍关闭的草稿不能移除部署。
    let saved = switch(home.path(), Some("first"), false)?;
    assert!(saved.status.success(), "{}", String::from_utf8_lossy(&saved.stderr));
    // 真实状态入口需报告版本，而非只报告 Bridge 文件是否存在。
    let initial = app(home.path()).args(["ui-migoto", "read"]).output()?;
    assert!(initial.status.success(), "{}", String::from_utf8_lossy(&initial.stderr));
    // 旧部署回执仍可只读展示，但展示身份绝不能当成删除许可。
    let initial: Value = serde_json::from_slice(&initial.stdout)?;
    assert_eq!(initial["importers"][0]["deployment"], json!({"library":"v1","importer":"v2"}));
    let mut command = app(home.path());
    command.args(["ui-migoto", "undeploy"]);
    let cancelled = complete(&mut command, &[json!({"importer":"example", "taskId":"41", "mode":"dx11"})])?;
    assert_kept(&cancelled);
    assert!(task.exists() && older.exists());
    let readback = app(home.path()).args(["ui-migoto", "read"]).output()?;
    assert!(readback.status.success());
    let state: Value = serde_json::from_slice(&readback.stdout)?;
    assert_eq!(state["importers"][0]["deployment"], initial["importers"][0]["deployment"]);
    // 部署、下载缓存和玩家目录三侧都保留原字节，而非同名空目录。
    let deployed_ini = fs::read(task.join("Importer/d3dx.ini"))?;
    assert_eq!(deployed_ini, b"deployed INI");
    let downloaded = fs::read(library.join("d3d11.dll"))?;
    let user = fs::read(data.join("Game/41/Mods/keep.ini"))?;
    assert_eq!(downloaded, b"downloaded copy");
    assert_eq!(user, b"user data");
    Ok(())
}
