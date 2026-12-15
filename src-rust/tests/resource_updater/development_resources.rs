//! 工作树与用户资源故意使用不同版本；断网即可区分检测来源和业务读者。
use super::{App, PROTON, fixture_bytes, game_resources, receipt, runtime_fixture, save, success};
use serde_json::{Value, json};
use std::{fs, io, path::Path, process::Command};
use tempfile::{TempDir, tempdir, tempdir_in};

// 资源仓库的父目录就是开发项目，不能让并发测试共用系统临时目录作为父目录。
fn worktree() -> io::Result<(TempDir, App)> {
    let project = tempdir()?;
    let app = App::with_repo(tempdir_in(project.path())?)?;
    Ok((project, app))
}

fn helper(app: &App) -> Command {
    // 与开发宿主派生的 Electron 助手相同，不依赖助手 cwd 推断工作树。
    let mut cmd = app.command();
    cmd.env("SSMT4_DESKTOP_PORT", "3100").env(ssmt4_linux::RESOURCE_ENV, app.repo.path());
    cmd
}

// 版本断言取自同一被测程序。并行编辑可能使其指纹与集成测试库不同。
fn build_id(app: &App) -> io::Result<String> {
    let output = success(app.command().arg("--version").output()?)?;
    Ok(String::from_utf8(output).map_err(io::Error::other)?.trim().to_owned())
}

// 使用临时资源目录声明一个新的同协议加载器。被测宿主与其余测试使用完全相同的二进制。
fn install_declarations(resources: &Path) -> io::Result<()> {
    let mut paths = runtime_fixture::install(resources)?;
    let path = paths.remove("loaders").ok_or_else(|| io::Error::other("缺少加载器模块"))?;
    let mut loaders: Value = toml::from_slice(&fixture_bytes(&path)?).map_err(io::Error::other)?;
    loaders["test-loader"] = loaders["dx11"].clone();
    loaders["test-loader"]["sequence"] = json!(100);
    loaders["test-loader"]["importers"] = json!(["demo"]);
    save(&path, toml::to_string(&loaders).map_err(io::Error::other)?)
}

// 未升级的目录不能从开发机上的另一份索引补齐。
fn check_legacy_layout(app: &App) -> io::Result<()> {
    fs::create_dir(app.repo.path().join("Runtime"))?;
    save(&app.repo.path().join("Runtime/loaders.toml"), "old = true")?;
    let failed = helper(app).args(["ui-migoto", "read"]).output()?;
    assert!(!failed.status.success());
    let message = String::from_utf8_lossy(&failed.stderr);
    assert!(message.contains("Runtime/sources.toml") && message.contains("恢复资源"));
    Ok(())
}

// 夹具只把映射放在开发目录；普通登记表中没有对应游戏名称。
fn check_importer(app: &App) -> io::Result<()> {
    let directory = app.repo.path().join("3DMigoto");
    fs::create_dir(&directory)?;
    save(
        &directory.join("sources.toml"),
        "version=2\n[[sources]]\nid='demo'\nname='Worktree'\ngame_id='example-game'\nrepo='example/demo'\n",
    )?;
    check_legacy_layout(app)?;
    install_declarations(app.repo.path())?;
    // 导入器设置直接读文件，不经过资源检测的版本回执。
    let status = receipt(helper(app).args(["ui-migoto", "read"]).output())?;
    assert_eq!(status["importers"][0]["name"], "Worktree");
    assert_eq!(status["importers"][0]["capabilities"][1]["mode"], "test-loader");
    assert_eq!(status["importers"][0]["gameName"], "示例游戏");
    Ok(())
}

#[test]
fn worktree_checks_and_game_readers_leave_both_resource_trees_untouched() -> io::Result<()> {
    let (_project, app) = worktree()?;
    let installed = app.status()?;
    let original = fixture_bytes(&app.active("resource/package.toml"))?;
    game_resources::seed(&app, false)?;
    // 向导的存储页显示实际工作树根，而不是账本目录或清单所在的子目录。
    let status = receipt(helper(&app).args(["resource-update", "desktop-status"]).output())?;
    assert_eq!(status["directory"], json!(app.repo.path()));
    // 未提交的开发清单必须立即生效，Git HEAD 的版本仍是 1。
    save(&app.repo.path().join(PROTON), "version = 42\nsources = []\n")?;
    let checked = receipt(helper(&app).args(["resource-update", "check"]).output())?;
    assert_eq!(checked["remote"]["Proton"], 42);
    assert_eq!(checked["remote"]["Game/Example Game"], 7);
    assert_eq!(checked["available"], false);
    // 桌面转发只交付版本映射，私有票据保留完整原生预览。
    let window = receipt(helper(&app).args(["resource-update", "desktop-check"]).output())?;
    assert_eq!(window["value"]["local"], checked["package"]["resources"]);
    assert_eq!(window["value"]["selected"], status["sources"][0]["id"]);
    assert_eq!(window["value"]["preview"], checked);
    assert_eq!(serde_json::from_str::<Value>(window["ticket"].as_str().unwrap())?, checked);
    let games = receipt(helper(&app).args(["resource-update", "games"]).output())?;
    assert_eq!(games[0]["id"], "example-game");
    let icon = success(helper(&app).args(["resource-update", "game-art", "example-game", "icon"]).output()?)?;
    assert_eq!(icon, fixture_bytes(&app.repo.path().join("Game/Example Game/icon.png"))?);
    check_importer(&app)?;
    // 直接调用原生命令，验证写保护不只是界面把按钮置灰。
    for action in ["apply", "restore", "local-git", "restore-local-git"] {
        let mut cmd = helper(&app);
        cmd.args(["resource-update", action]);
        match action {
            "apply" => {
                cmd.arg("a".repeat(40));
            }
            "restore" => (),
            _ => {
                cmd.arg(app.repo.path()).arg("HEAD");
            }
        }
        assert!(!cmd.output()?.status.success(), "开发助手不应执行 {action}");
    }
    // 同一 HOME 和 cwd 的普通助手仍用原账本，不能从 SQLite 看见开发游戏。
    assert_eq!(app.status()?, installed);
    assert_eq!(receipt(app.command().args(["resource-update", "games"]).output())?, json!([]));
    assert_eq!(fixture_bytes(&app.active("resource/package.toml"))?, original);
    assert!(!app.repo.path().join("resource/package.toml").exists());
    Ok(())
}

#[test]
fn worktree_version_is_local_and_missing_files_do_not_fall_back() -> io::Result<()> {
    let (project, app) = worktree()?;
    app.status()?;
    let dev_db = project.path().join(".SSMT4-Linux/config/ssmt4.sqlite3");
    assert!(!dev_db.try_exists()?);
    let version_file = project.path().join(".version");
    save(&version_file, r#"{"version":"7.1.0","added":["新增条目"],"fixed":[],"removed":[]}"#)?;
    let file = "SSMT4-Linux/sources.toml";
    let working = app.repo.path().join(file);
    for (path, version) in [(&working, "9.0.0"), (&app.active(file), "2.0.0")] {
        fs::create_dir_all(path.parent().unwrap())?;
        save(path, format!("version = '{version}'\nsources = []\n"))?;
    }
    let check = || receipt(helper(&app).args(["ui-version", "check"]).output());
    let dev = check()?;
    assert_eq!(dev["local"], env!("SSMT4_VERSION"));
    assert_eq!(dev["build"], build_id(&app)?);
    assert_eq!(dev["sources"][0]["release"], json!({"tag":"7.1.0","status":"update"}));
    assert_eq!(dev["configuration"], json!(version_file));
    assert_eq!(receipt(helper(&app).args(["ui-version", "edit"]).output())?, json!(version_file));
    // 工作树软件版本检查无需读取发布源，也不初始化开发业务库。
    assert!(!dev_db.try_exists()?);
    // 只有资源变量、没有宿主的开发端口时，普通助手不能被切换到工作树。
    let prod = receipt(
        app.command()
            .env_remove("SSMT4_DESKTOP_PORT")
            .env(ssmt4_linux::RESOURCE_ENV, app.repo.path())
            .args(["ui-version", "check"])
            .output(),
    )?;
    assert_eq!(prod["configuration"], json!(app.active(file)));
    assert_eq!(prod["build"], dev["build"]);
    assert_eq!(prod["sources"], json!([]));
    fs::remove_file(&working)?;
    assert_eq!(check()?, dev);
    save(&version_file, r#"{"version":"0.0.0-alpha","added":["新增条目"],"fixed":[],"removed":[]}"#)?;
    assert_eq!(check()?["sources"][0]["release"], json!({"tag":"0.0.0-alpha","status":"local_newer"}));
    // 即使生产配置仍然完好，项目版本文件缺失或损坏也不能回退。
    save(&version_file, r#"{"version":"v7.1.0"}"#)?;
    let invalid = helper(&app).args(["ui-version", "check"]).output()?;
    assert!(!invalid.status.success() && String::from_utf8_lossy(&invalid.stderr).contains(version_file.to_str().unwrap()));
    fs::remove_file(&version_file)?;
    let failure = helper(&app).args(["ui-version", "check"]).output()?;
    assert!(!failure.status.success() && String::from_utf8_lossy(&failure.stderr).contains(version_file.to_str().unwrap()));
    let missing = app.repo.path().join("absent");
    let failure = helper(&app).env(ssmt4_linux::RESOURCE_ENV, &missing).args(["resource-update", "check"]).output()?;
    assert!(!failure.status.success() && String::from_utf8_lossy(&failure.stderr).contains(missing.to_str().unwrap()));
    assert!(!missing.exists());
    Ok(())
}

#[test]
fn worktree_explicit_preview_reads_catalog_and_reports_project_version() -> io::Result<()> {
    let (project, app) = worktree()?;
    app.status()?;
    let version_file = project.path().join(".version");
    save(&version_file, r#"{"version":"7.1.0-rc.3"}"#)?;
    let relative = "SSMT4-Linux/sources.toml";
    let working = app.repo.path().join(relative);
    let bundled = app.home.path().join("resource").join(relative);
    // 三棵资源树有不同名称；比较结果必须能识别误读生产目录的情况。
    for (file, name) in [(&working, "Worktree mirror"), (&app.active(relative), "Installed mirror"), (&bundled, "Bundled mirror")] {
        fs::create_dir_all(file.parent().unwrap())?;
        save(
            file,
            format!(
                r#"version = 1
[[sources]]
name = "{name}"
release_url = "https://mirror.invalid/releases/latest"
tag_pointer = "/tag_name"
page_url = "https://mirror.invalid/releases"
"#
            ),
        )?;
    }

    let offline = receipt(helper(&app).args(["ui-version", "check"]).output())?;
    assert!(!offline.as_object().unwrap().contains_key("includePrereleases"));
    assert_eq!(offline["sources"][0]["release"], json!({"tag": "7.1.0-rc.3", "status": "update"}));
    let check_preview = || receipt(helper(&app).args(["ui-version", "check-preview"]).output());
    let preview = check_preview()?;
    assert_eq!(
        preview,
        json!({
            "local": "7.1.0-rc.3", "build": build_id(&app)?, "configuration": version_file,
            "worktree": true, "includePrereleases": true,
            "sources": [{"name": "Worktree mirror", "release": {"status": "preview_unsupported"}}]
        })
    );
    // 用同一个测试账户启动普通助手，确认开发版选项没有改变生产存储的选择。
    let installed = receipt(app.command().args(["ui-version", "check-preview"]).output())?;
    assert!(!installed.as_object().unwrap().contains_key("worktree"));
    assert_eq!(installed["includePrereleases"], true);
    assert_eq!(installed["sources"][0]["name"], "Installed mirror");
    fs::remove_file(&working)?;
    assert_eq!(check_preview()?["sources"], json!([]));
    assert!(!project.path().join(".SSMT4-Linux/config/ssmt4.sqlite3").try_exists()?);
    Ok(())
}

#[test]
fn development_and_production_persist_independent_storage() -> io::Result<()> {
    let (project, app) = worktree()?;
    let dev = |args: &[&str]| receipt(helper(&app).args(args).output());
    let prod = |args: &[&str]| receipt(app.command().args(args).output());
    let dev_root = project.path().join(".SSMT4-Linux");
    let prod_root = app.home.path().join(".SSMT4-Linux");
    let dev_control = dev_root.join("locations");
    let prod_control = prod_root.join("locations");
    let layout = |root: &Path, config: &Path| {
        json!({
            "data": root, "config": config, "logs": root.join("logs"),
        })
    };
    let bootstrap = ["storage-bootstrap"];
    let storage = ["ui-storage"];
    let preferences = ["ui-preferences"];

    // 首次启动开发助手时生产库尚不存在；回执正确但在 HOME 建了库也算失败。
    assert_eq!(dev(&bootstrap)?["active"], layout(&dev_root, &dev_root.join("config")));
    assert!(dev_control.join("sessions").is_dir());
    assert!(!prod_root.try_exists()?);
    assert_eq!(prod(&bootstrap)?["active"], layout(&prod_root, &prod_root.join("config")));
    assert!(prod_control.join("sessions").is_dir());
    dev(&["ui-preferences", "theme", "light"])?;
    prod(&["ui-preferences", "language", "en"])?;

    let dev_config = project.path().join("custom-config");
    let prod_config = app.home.path().join("custom-config");
    for config in [&dev_config, &prod_config] {
        fs::create_dir(config)?;
    }
    // 两个计划可以同时存在，启动生产助手不能激活或清除开发计划。
    assert_eq!(dev(&["ui-storage", "set", "config", dev_config.to_str().unwrap()])?["pending"], true);
    let dev_index = fs::read(dev_control.join("locations.json"))?;
    assert_eq!(prod(&storage)?["pending"], false);
    assert_eq!(prod(&["ui-storage", "set", "config", prod_config.to_str().unwrap()])?["pending"], true);
    let activated = prod(&bootstrap)?;
    assert_eq!(activated["active"], layout(&prod_root, &prod_config));
    assert_eq!(activated["pending"], false);
    let dev_after_prod = fs::read(dev_control.join("locations.json"))?;
    assert_eq!(dev_after_prod, dev_index, "生产启动不能写入开发索引");
    let prod_index = fs::read(prod_control.join("locations.json"))?;
    let still_pending = dev(&storage)?;
    assert_eq!(still_pending["next"], layout(&dev_root, &dev_config));
    assert_eq!(still_pending["pending"], true);
    let activated = dev(&bootstrap)?;
    assert_eq!(activated["active"], layout(&dev_root, &dev_config));
    assert_eq!(activated["pending"], false);
    let prod_after_dev = fs::read(prod_control.join("locations.json"))?;
    assert_eq!(prod_after_dev, prod_index, "开发启动不能写入生产索引");
    for base in [project.path(), app.home.path()] {
        assert!(!base.join(".ssmt4-linux-locations").try_exists()?);
    }

    // 迁移必须真的把库发布到目标，不能只检查用于设置页面的布局回执。
    for config in [&dev_config, &prod_config] {
        assert!(config.join("ssmt4.sqlite3").is_file(), "{}", config.display());
    }
    // 两端各改一个不同的设置，迁移后仍应保留自己的另一项默认值。
    let dev_preferences = dev(&preferences)?;
    let prod_preferences = prod(&preferences)?;
    assert_eq!(dev_preferences["theme"], "light");
    assert_eq!(dev_preferences["language"], "zh-CN");
    assert_eq!(prod_preferences["theme"], "dark");
    assert_eq!(prod_preferences["language"], "en");
    Ok(())
}

#[test]
fn invalid_inherited_markers_do_not_fall_back_to_production_storage() -> io::Result<()> {
    let (project, app) = worktree()?;
    // 无效的标记不能选择开发目录，也不能意外触发普通用户目录的初始化。
    // 即使目录真实存在，通过符号链接继承的环境也不能被当成工作树。
    let linked = project.path().join("linked");
    std::os::unix::fs::symlink(app.repo.path(), &linked)?;
    for port in ["0", "65536", "invalid"] {
        let output = helper(&app).env("SSMT4_DESKTOP_PORT", port).arg("storage-bootstrap").output()?;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("端口无效"));
    }
    for path in [Path::new("relative"), linked.as_path()] {
        let output = helper(&app).env(ssmt4_linux::RESOURCE_ENV, path).arg("storage-bootstrap").output()?;
        assert!(!output.status.success());
    }
    assert!(!app.home.path().join(".SSMT4-Linux").exists());
    assert!(!project.path().join(".SSMT4-Linux").exists());
    Ok(())
}

#[test]
fn development_bootstrap_and_layout_changes_reject_production_overlap() -> io::Result<()> {
    // 在独立工作树和 HOME 下模拟同一用户误选路径，所有拒绝都必须保持现场。
    let (project, app) = worktree()?;
    let dev = |args: &[&str]| helper(&app).args(args).output();
    let prod = |args: &[&str]| receipt(app.command().args(args).output());
    let bootstrap = ["storage-bootstrap"];
    let dev_root = project.path().join(".SSMT4-Linux");
    let overlap = |output: std::process::Output| {
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("重叠"));
    };
    // 同一个物理根不能同时承担两个档案，即使两边都还没有建库。
    overlap(helper(&app).env("HOME", project.path()).args(bootstrap).output()?);
    assert!(!dev_root.exists());

    // 正式配置先迁到自定义位置；只拒绝默认目录会漏掉实际生产库。
    prod(&bootstrap)?;
    let config = app.home.path().join("custom-production-config");
    fs::create_dir(&config)?;
    prod(&["ui-storage", "set", "config", config.to_str().unwrap()])?;
    prod(&bootstrap)?;
    let production = config.join("ssmt4.sqlite3");
    // 字节快照用于核对随后所有失败的开发操作均未写入此库。
    let before = fs::read(&production)?;

    // 界面设置不能安排指向正式库的切换；还要拦截索引外部编辑。
    receipt(dev(&bootstrap))?;
    overlap(dev(&["ui-storage", "set", "config", config.to_str().unwrap()])?);
    let index = dev_root.join("locations/locations.json");
    let baseline = fs::read(&index)?;
    // 先保存合法待办，再只改目标路径，保留索引中的认证信息。
    let destination = project.path().join("custom-development-config");
    fs::create_dir(&destination)?;
    receipt(dev(&["ui-storage", "set", "config", destination.to_str().unwrap()]))?;
    let mut pending: Value = serde_json::from_reader(fs::File::open(&index)?)?;
    pending["pending"]["next"]["config"] = json!(&config);
    save(&index, serde_json::to_vec(&pending)?)?;
    // 模拟离线编辑绕过界面后，启动仍须独立验证待生效布局。
    let boot = receipt(dev(&bootstrap))?;
    assert_eq!(boot["active"]["config"], json!(dev_root.join("config")));
    assert!(boot["error"].as_str().unwrap().contains("重叠"));
    let mut active: Value = serde_json::from_slice(&baseline)?;
    active["active"]["config"] = json!(&config);
    save(&index, serde_json::to_vec(&active)?)?;
    overlap(dev(&bootstrap)?);
    // 恢复合法的默认布局，下一次启动失败才可归因于文件身份而非索引格式。
    save(&index, baseline)?;
    let dev_database = dev_root.join("config/ssmt4.sqlite3");
    fs::remove_file(&dev_database)?;
    // 两个目录虽不同但主文件是同一 inode，须在打开 SQLite 前拒绝。
    fs::hard_link(&production, dev_database)?;
    let linked = dev(&bootstrap)?;
    assert!(!linked.status.success());
    assert!(String::from_utf8_lossy(&linked.stderr).contains("硬链接"));
    let after = fs::read(production)?;
    assert_eq!(after, before);
    Ok(())
}
