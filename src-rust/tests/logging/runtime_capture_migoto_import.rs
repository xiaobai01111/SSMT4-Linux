//! 使用断开的独立绑定验证正文 I/O 与启动器自有工作区的权限分离。

use super::*;

struct Fixture {
    home: tempfile::TempDir,
    db: Connection,
    data: PathBuf,
}

fn offline_import() -> Result<Fixture, Box<dyn std::error::Error>> {
    const TOKEN: &str = "ab0123456789abcdab0123456789abcd";
    let home = tempfile::tempdir()?;
    let (paths, db) = storage(home.path())?;
    let data = active_path(&paths, "data")?.to_owned();
    let task = data.join("Game/43");
    let root = home.path().join("Detached disk");
    fs::create_dir_all(task.join("Prefix"))?;
    // 原盘已断开，只有本地任务令牌与曾经指向外部的目录映射仍在。
    fixture_file(&task.join(".ssmt4-import"), TOKEN)?;
    symlink(&root, task.join("Body"))?;
    let source = root.to_str().ok_or_else(|| io::Error::other("测试的外部路径不是 UTF-8"))?;
    // 离线分支不做 inode 比对；源标识仅用于满足实际迁移的列约束。
    let sql = "INSERT INTO game_directory_imports (game_id,job_id,folder,root,root_id,channel,entry,workspace_token)
        VALUES ('first',43,'Body',?1,zeroblob(32),'test','Game.exe',?2)";
    let inserted = db.execute(sql, (source, TOKEN));
    inserted?;
    Ok(Fixture { home, db, data })
}

fn open_mod_folder(home: &Path) -> io::Result<Output> {
    complete(app(home).args(["ui-migoto", "mod-folder"]), &[json!({"game":"first","task":"43","workspace":"dx11"})])
}

fn reply(output: Output) -> io::Result<Value> {
    if !output.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn offline_game_import_keeps_owned_mods_separate_from_the_body() -> TestResult {
    let Fixture { home, db, data } = offline_import()?;
    let task = data.join("Game/43");
    let source = data.join("resource/3DMigoto");
    fs::create_dir_all(&source)?;
    // 仅需活动的导入器映射，不安装 Bridge，也不依赖发行附件。
    fixture_file(
        &source.join("sources.toml"),
        br#"
        [[sources]]
        id = "example"
        name = "Example"
        game_id = "first"
        repo = "example/game"
    "#,
    )?;
    let actual = reply(open_mod_folder(home.path())?)?;
    assert_eq!(actual["path"], json!(task.join("Mod/DX11/Mods")));
    let deployed = stage(&data, "43")?;
    let retained = task.join("Mod/DX11/ShaderFixes/keep.ini");
    // 外部盘离线不妨碍本地工作区，但任务号仍不能授权清空没有签发凭据的部署。
    assert_kept(&switch(home.path(), None, false)?);
    assert!(deployed.exists());
    let original = fs::read(&retained)?;
    assert_eq!(original, b"user data");
    // 旧任务号与令牌仍在磁盘上，失去登记后也不允许从 IPC 写入。
    let deleted = db.execute("DELETE FROM game_directory_imports WHERE game_id='first'", []);
    deleted?;
    let stale = open_mod_folder(home.path())?;
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("游戏任务已变化"));
    // 撤销登记不会清理 ShaderFixes；玩家仍可从原任务目录取回资源。
    let after = fs::read(&retained)?;
    assert_eq!(after, original);
    Ok(())
}

fn open_prefix(home: &Path, prefix: &Path) -> io::Result<Output> {
    // Prefix 操作接受界面确认的原始路径，不与配置 JSON 共用输入格式。
    let mut child = app(home).args(["ui-game-profile", "open-prefix", "first"]).stdin(Stdio::piped()).spawn()?;
    let mut stdin = child.stdin.take().ok_or_else(|| io::Error::other("测试的 Prefix 输入管道不可用"))?;
    stdin.write_all(prefix.as_os_str().as_encoded_bytes())?;
    drop(stdin);
    child.wait_with_output()
}

#[test]
fn offline_game_import_never_falls_back_but_can_open_private_prefix() -> TestResult {
    let Fixture { home, data, .. } = offline_import()?;
    let home = home.path();
    let entry = home.join("Outside.exe");
    fixture_file(&entry, b"outside the import")?;
    let request = &[json!({"launch":{"executable":entry}})];
    drop(reply(complete(app(home).args(["ui-game-profile", "save", "first"]), request)?)?);
    let prefix = data.join("Game/43/Prefix");
    let opened = reply(open_prefix(home, &prefix)?)?;
    assert_eq!(opened["path"], json!(prefix));
    // 路径查询与使用已保存配置的实际启动均须重新核对导入来源。
    let preview = complete(app(home).args(["ui-game-profile", "paths", "first"]), request)?;
    // 刻意不提供会话环境；错误必须发生在请求独立会话之前。
    let launch = app(home).env_remove("XDG_RUNTIME_DIR").args(["ui-game-profile", "launch", "first"]).output()?;
    for output in [preview, launch] {
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("导入的游戏源目录离线"));
    }
    Ok(())
}
