//! 用桌面实际调用的助手验证禁用与磁盘清理提交在同一次保存中。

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
fn migoto_disable_removes_only_managed_deployments() -> TestResult {
    let home = tempfile::tempdir()?;
    let (paths, db) = storage(home.path())?;
    let data = active_path(&paths, "data")?;
    install(&db, "first", 41)?;
    install(&db, "second", 42)?;
    // 已卸载的旧任务只剩成功历史，单游戏关闭也应该回收它。
    let history = db.execute("INSERT INTO install_history VALUES (40,'game','first','complete','first',NULL,NULL)", []);
    history?;
    let historical = stage(data, "40")?;
    let first = stage(data, "41")?;
    let unrelated = stage(data, "99")?;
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
    // 租约释放后保存单游戏开关；另一游戏应保留到全局关闭。
    let second = stage(data, "42")?;
    let output = switch(home.path(), Some("first"), false)?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!historical.exists() && !first.exists() && second.exists());
    let output = switch(home.path(), None, false)?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!second.exists() && unrelated.exists());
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

// 取消操作按当前游戏任务定位；即使旧任务编号和缓存也存在，不能一并清除。
#[test]
fn migoto_explicit_undeploy_only_removes_its_task() -> TestResult {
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
    let initial: Value = serde_json::from_slice(&initial.stdout)?;
    assert_eq!(initial["importers"][0]["deployment"], json!({"library":"v1","importer":"v2"}));
    let mut command = app(home.path());
    command.args(["ui-migoto", "undeploy"]);
    let cancelled = complete(&mut command, &[json!({"importer":"example"})])?;
    assert!(cancelled.status.success(), "{}", String::from_utf8_lossy(&cancelled.stderr));
    let state: Value = serde_json::from_slice(&cancelled.stdout)?;
    let deployed = state["importers"][0].get("deployment");
    assert!(deployed.is_none());
    assert!(!task.exists() && older.exists());
    // 旧任务不属于这次显式取消，仍可随全局关闭处理。
    // 下载与用户 Mod 各自独立于部署目录。
    let downloaded = fs::read(library.join("d3d11.dll"))?;
    let user = fs::read(data.join("Game/41/Mods/keep.ini"))?;
    assert_eq!(downloaded, b"downloaded copy");
    assert_eq!(user, b"user data");
    Ok(())
}
