//! 使用真实 Git 提交和无密钥的隔离安装核对整批交付、桌面快照及原生读取。
use super::{App, INDEX, fixture_bytes, receipt, relocate, runtime_fixture, save, success};
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

fn setup() -> io::Result<(App, PathBuf)> {
    let mut app = App::new()?;
    let executable = Path::new(env!("CARGO_BIN_EXE_ssmt4-linux"));
    let distribution = tempfile::tempdir_in(executable.parent().ok_or_else(|| io::Error::other("测试宿主缺少父目录"))?)?;
    let root = distribution.path();
    fs::create_dir(root.join("bin"))?;
    fs::hard_link(executable, root.join("bin/ssmt4-linux"))?;
    runtime_fixture::install(&root.join("resource"))?;
    // 随包登记可用于显示在线检测能力，各端到端用例显式导入本地 Git，无需联网。
    let sources = root.join("resource").join(INDEX);
    fs::create_dir_all(sources.parent().unwrap())?;
    fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("resource").join(INDEX), sources)?;
    app.distribution = Some(distribution);
    let paths = runtime_fixture::install(app.repo.path())?;
    Ok((app, paths["componentLibraries"].clone()))
}

fn release(app: &App, version: &str) -> io::Result<String> {
    let root = app.repo.path().join("Runtime");
    let file = root.join("sources.toml");
    let bytes = fs::read_to_string(&file)?;
    // 保留真实索引原有的模块列表。通过不同版号生成多个不可变提交。
    let body = bytes.split_once('\n').ok_or_else(|| io::Error::other("缺少运行声明"))?.1;
    save(&file, format!("version='{version}'\n{body}"))?;
    app.git(&["add", "--", "Runtime"])?;
    app.record_snapshot()
}

// 模拟维护者只保存并提交 Runtime 内的文件，无需改动入口或生成额外文件。
fn commit_files(app: &App) -> io::Result<String> {
    app.git(&["add", "--", "Runtime"])?;
    app.record_snapshot()
}

fn store(app: &App) -> PathBuf {
    // 快照和活动选择与可整树移动的普通资源目录相互独立。
    app.home.path().join(".SSMT4-Linux/runtime-updates")
}

fn active_digest(app: &App) -> io::Result<String> {
    let raw = fixture_bytes(&store(app).join("selection.toml"))?;
    let state: toml::Table = toml::from_slice(&raw).map_err(io::Error::other)?;
    Ok(state["active"].as_str().unwrap().to_owned())
}

// 用显示名称区分两次交付，存储类型与实际安装目录都保持不变。
fn change_label(path: &Path, label: &str) -> io::Result<()> {
    let mut catalog: Value = toml::from_slice(&fixture_bytes(path)?).map_err(io::Error::other)?;
    catalog["libraries"][0]["label"] = label.into();
    save(path, toml::to_string(&catalog).map_err(io::Error::other)?)
}

// 每次启动全新的助手，避免进程缓存掩盖磁盘上的发布问题。
fn desktop(app: &App) -> io::Result<Value> {
    let projection = receipt(app.command().arg("runtime-declarations").output())?;
    Ok(projection["data"].clone())
}

#[test]
fn runtime_publication_pins_all_modules_and_never_downgrades() -> io::Result<()> {
    let (app, catalog) = setup()?;
    let before = app.status()?;
    let original = fixture_bytes(&app.active(INDEX))?;
    change_label(&catalog, "Original")?;
    let first = release(&app, "9.9.0")?;
    let preview = app.check()?;
    assert_eq!(preview["statuses"]["Runtime"], "remoteNewer");
    assert_eq!(preview["remote"]["Runtime"], "9.9.0");
    assert_eq!(preview["available"], true);
    assert_eq!(before, preview["package"]);
    let bundled = desktop(&app)?;
    assert_ne!(bundled["componentLibraries"]["libraries"][0]["label"], "Original");
    // 确认期间上游再次升版，索引与模块必须同时取自第一次检测的提交。
    change_label(&catalog, "Next")?;
    let next = release(&app, "9.10.0")?;
    let installed = app.apply(&first)?;
    assert_eq!(installed["changed"], true);
    assert_eq!(installed["restartRequired"], true);
    let pinned = format!("release:{}", active_digest(&app)?);
    let label = |data: &Value| data["componentLibraries"]["libraries"][0]["label"].clone();
    assert_eq!(label(&desktop(&app)?), "Original");
    assert_eq!(app.check()?["statuses"]["Runtime"], "remoteNewer");
    assert_eq!(app.apply(&next)?["package"]["resources"]["Runtime"], "9.10.0");
    assert_eq!(label(&desktop(&app)?), "Next");
    // 原生版本库与窗口表单应读取同一份身份和名称。
    let live = receipt(app.command().args(["ui-versions", "catalog"]).output())?;
    assert_eq!(live[0]["label"], "Next");
    // 模拟尚未退出的旧窗口向宿主发起新的业务请求。
    let old = receipt(app.command().env("SSMT4_RUNTIME_SELECTION", pinned).args(["ui-versions", "catalog"]).output())?;
    assert_eq!(old[0]["label"], "Original");
    assert_eq!(app.check()?["available"], false);
    // 同版重复应用和回放旧提交都不得替换指针或要求重启。
    assert_eq!(app.apply(&next)?["restartRequired"], false);
    assert_eq!(app.apply(&first)?["changed"], false);
    assert_eq!(fixture_bytes(&app.active(INDEX))?, original);
    assert_eq!(app.status()?["resources"]["Runtime"], "9.10.0");
    Ok(())
}

#[test]
fn malformed_or_incomplete_batches_leave_the_last_good_snapshot_readable() -> io::Result<()> {
    let (app, catalog) = setup()?;
    let good = release(&app, "9.0.0")?;
    app.apply(&good)?;
    let expected = desktop(&app)?;
    // 校验失败时，字节级比对可以识别错误地切换到等效内容的其他指针。
    let selection = store(&app).join("selection.toml");
    let pointer = fixture_bytes(&selection)?;
    // 分别拒绝非法版本、语法错误、语法正确但不支持的能力和缺少正文。
    release(&app, "9.01.0")?;
    assert!(app.check().is_err());
    for (version, body) in [("9.1.0", "bad ["), ("9.2.0", "libraries = []")] {
        save(&catalog, body)?;
        let commit = release(&app, version)?;
        assert!(app.apply(&commit).is_err());
        assert_eq!(desktop(&app)?, expected);
    }
    relocate(&catalog, &app.home.path().join("missing"))?;
    let missing = release(&app, "9.3.0")?;
    assert!(app.apply(&missing).is_err());
    assert_eq!(fixture_bytes(&selection)?, pointer);
    assert_eq!(desktop(&app)?, expected);
    // 同版必须验证模块，低于历史版本的提交无需请求成员。
    let same = release(&app, "9.0.0")?;
    assert!(app.apply(&same).is_err());
    release(&app, "8.0.0")?;
    assert_eq!(app.check()?["statuses"]["Runtime"], "localNewer");
    Ok(())
}

#[test]
fn full_restore_verifies_and_publishes_the_runtime_batch() -> io::Result<()> {
    let (app, catalog) = setup()?;
    change_label(&catalog, "Restored")?;
    let commit = release(&app, "9.0.0")?;
    app.status()?;
    // 模拟已安装的数据盘移走，触发整树恢复入口，旧目录仍作为独立备份保留。
    relocate(&app.active(""), &app.home.path().join("backup"))?;
    success(app.command().arg("storage-bootstrap").output()?)?;
    let report = receipt(app.command().args(["resource-update", "restore-local-git"]).arg(app.repo.path()).arg(commit).output())?;
    assert_eq!(report["restartRequired"], true);
    assert_eq!(report["package"]["resources"]["Runtime"], "9.0.0");
    assert_eq!(desktop(&app)?["componentLibraries"]["libraries"][0]["label"], "Restored");
    Ok(())
}

#[test]
fn corrupted_snapshot_cannot_impersonate_an_installed_version() -> io::Result<()> {
    let (app, _) = setup()?;
    let commit = release(&app, "9.0.1")?;
    app.apply(&commit)?;
    // 保留合法 TOML 并只改动字节，读取器应在把内容用于业务前识别摘要不一致。
    let hash = active_digest(&app)?;
    let mut file = fs::OpenOptions::new().append(true).open(store(&app).join(format!("{hash}.toml")))?;
    file.write_all(b" ")?;
    drop(file);
    assert!(desktop(&app).unwrap_err().to_string().contains("身份已经变化"));
    assert!(app.status().is_err());
    // 故障状态不认可坏正文。保留回滚动作且回滚不重新访问更新来源。
    let status = receipt(app.command().args(["resource-update", "runtime-status"]).output())?;
    assert_eq!(status["verified"], false);
    assert_eq!(status["rollback"], true);
    assert_eq!(status["version"], status["bundledVersion"]);
    assert!(status["error"].as_str().is_some_and(|error| error.contains("身份已经变化")));
    let distribution = app.distribution.as_ref().unwrap().path().join("resource").join(INDEX);
    // 损坏的随包来源配置不能剥夺离线回滚，也不能把已完成回滚报告成失败。
    save(&distribution, "sources = [")?;
    let offline = receipt(app.command().args(["resource-update", "runtime-status"]).output())?;
    assert_eq!(offline["configured"], false);
    assert_eq!(offline["rollback"], true);
    assert!(offline["sourceError"].is_string());
    let rolled_back = receipt(app.command().args(["resource-update", "runtime-rollback"]).output())?;
    assert_eq!(rolled_back["version"], status["bundledVersion"]);
    assert_eq!(rolled_back["restart"], true);
    assert!(rolled_back["sourceError"].is_string());
    Ok(())
}

#[test]
fn legacy_commits_still_update_ordinary_resources() -> io::Result<()> {
    let (app, _) = setup()?;
    let before = app.status()?;
    // 没有入口的旧分支仍可以独立更新普通清单。
    let path = app.repo.path().join(super::PROTON);
    save(&path, "version=2\nsources=[]\n")?;
    let commit = app.record_snapshot()?;
    assert!(app.check()?["remote"]["Runtime"].is_null());
    let update = app.apply(&commit)?;
    assert_eq!(update["package"]["resources"]["Proton"], 2);
    assert_eq!(update["package"]["resources"]["Runtime"], before["resources"]["Runtime"]);
    assert_eq!(update["restartRequired"], false);
    // 一旦存在入口，缺少已引用模块必须报错。
    app.git(&["add", "--", "Runtime/sources.toml"])?;
    let broken = app.record_snapshot()?;
    let missing = app.check().unwrap_err();
    assert!(missing.to_string().contains("固定提交缺少 Runtime/"));
    assert!(app.apply(&broken).is_err());
    assert!(!store(&app).join("selection.toml").exists());
    Ok(())
}

#[test]
fn same_version_changes_survive_restart_and_respect_manual_rollback() -> io::Result<()> {
    let (app, catalog) = setup()?;
    let original = desktop(&app)?;
    let first = commit_files(&app)?;
    let original_status = app.check()?;
    assert_eq!(original_status["statuses"]["Runtime"], "synced");
    assert_eq!(original_status["available"], false);
    assert_eq!(app.apply(&first)?["changed"], false);
    // 入口内容完全不动，仅提交子目录中的一个文件。
    change_label(&catalog, "First")?;
    let a = commit_files(&app)?;
    assert_eq!(app.check()?["statuses"]["Runtime"], "pending");
    assert_eq!(app.apply(&a)?["restartRequired"], true);
    let installed = desktop(&app)?;
    assert_ne!(installed, original);
    assert_eq!(installed["componentLibraries"]["libraries"][0]["label"], "First");
    change_label(&catalog, "Other")?;
    let b = commit_files(&app)?;
    assert_eq!(app.apply(&b)?["changed"], true);
    let changed = desktop(&app)?;
    assert_eq!(changed["componentLibraries"]["libraries"][0]["label"], "Other");
    let rollback = receipt(app.command().args(["resource-update", "runtime-rollback"]).output())?;
    assert_eq!(rollback["restart"], true);
    assert_eq!(desktop(&app)?, installed);
    check_rollback(&app)?;
    // 新修订仍可正常进入普通同步。
    change_label(&catalog, "Fixed")?;
    let fixed = commit_files(&app)?;
    assert_eq!(app.apply(&fixed)?["changed"], true);
    assert_eq!(desktop(&app)?["componentLibraries"]["libraries"][0]["label"], "Fixed");
    Ok(())
}

fn check_rollback(app: &App) -> io::Result<()> {
    // 另一项普通更新改变提交号，但不能绕过手动回滚。
    save(&app.repo.path().join(super::PROTON), "version=2\nsources=[]\n")?;
    let unrelated = app.record_snapshot()?;
    let preview = app.check()?;
    assert_eq!(preview["statuses"]["Runtime"], "rolledBack");
    assert_eq!(preview["available"], true);
    let update = app.apply(&unrelated)?;
    assert_eq!(update["restartRequired"], false);
    assert_eq!(update["package"]["resources"]["Proton"], 2);
    assert_eq!(app.check()?["available"], false);
    Ok(())
}

#[test]
fn index_additions_and_removals_count_but_unreferenced_files_do_not() -> io::Result<()> {
    let (app, _) = setup()?;
    let root = app.repo.path().join("Runtime");
    let index = root.join("sources.toml");
    let raw = fs::read_to_string(&index)?;
    fs::create_dir_all(root.join("test/deep"))?;
    save(&root.join("test/deep/new.toml"), "value=1")?;
    assert_eq!(app.apply(&commit_files(&app)?)?["changed"], false);
    // 入口新增可选模块并再次撤下，版号未变。
    save(&index, format!("{raw}\nextra='test/deep/new.toml'\n"))?;
    assert_eq!(app.apply(&commit_files(&app)?)?["changed"], true);
    save(&index, raw)?;
    assert_eq!(app.apply(&commit_files(&app)?)?["changed"], true);
    assert_eq!(app.check()?["statuses"]["Runtime"], "synced");
    Ok(())
}
