//! 用真实启动器、Git 对象库和独立 HOME 验证更新回执及中断后的业务读取。

mod cache_resource;
#[cfg(debug_assertions)]
mod development_resources;
// 游戏包沿用同一真实 Git 夹具，但使用独立版号、文件格式与 SQLite 表。
mod game_resources;
// 启动读者与账本重建使用相同夹具，故障则来自不同的本机存储现状。
mod resource_ledger_startup;
// 目录丢失的离线重检与显式全量拉取分开覆盖，两者不可相互替代。
mod resource_missing;
mod resource_restore;
// 开发工作树与已安装版本的升级共用一份真实运行声明夹具。
#[path = "../fixtures/runtime.rs"]
mod runtime_fixture;
mod runtime_versions;

use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::{TempDir, tempdir};

const INDEX: &str = "resource/sources.toml";
const PROTON: &str = "Proton/sources.toml";
const DXVK: &str = "Dxvk/sources.toml";
const VKD3D: &str = "Vkd3d/sources.toml";
const MODS: &str = "Mods/sources.toml";

// 模拟发行树和 Git 上游各持独立字节，来源检测不会连接外部站点。
// 此处保留旧版整数索引，才能验证已有安装升级到字符串版本 "1.0.0"。
const INDEX_FIXTURE: &str = r#"version = 1

[[sources]]
id = "fixture"
name = "Fixture"
commit_url = "https://fixture.invalid/commit"
commit_pointer = "/sha"
file_url = "https://fixture.invalid/{commit}/{path}"
tree_url = "https://fixture.invalid/{commit}/tree"
"#;

struct App {
    // 两个目录分别销毁，模拟远程的提交永远不会进入测试用户的数据根。
    home: TempDir,
    repo: TempDir,
    distribution: Option<TempDir>,
}

fn save(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    // 写入错误带上具体路径，便于定位夹具中的主动破坏步骤。
    let written = fs::write(path, contents);
    written.map_err(|e| io::Error::new(e.kind(), format!("写入测试清单 {}：{e}", path.display())))
}

fn fixture_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let contents = fs::read(path);
    contents.map_err(|e| io::Error::new(e.kind(), format!("读取测试文件 {}：{e}", path.display())))
}

// 夹具用同一文件系统内的改名模拟移走与放回；不能用复制替代，否则会换掉 inode。
fn relocate(source: &Path, dest: &Path) -> io::Result<()> {
    let moved = fs::rename(source, dest);
    moved.map_err(|e| io::Error::new(e.kind(), format!("移动 {} 至 {}：{e}", source.display(), dest.display())))
}

fn success(output: Output) -> io::Result<Vec<u8>> {
    // 错误走标准错误，只有成功退出的输出可以当作 JSON 或提交号。
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()))
}

fn receipt(output: io::Result<Output>) -> io::Result<Value> {
    Ok(serde_json::from_slice(&success(output?)?)?)
}

impl App {
    fn new() -> io::Result<Self> {
        Self::with_repo(tempdir()?)
    }

    fn with_repo(repo: TempDir) -> io::Result<Self> {
        let app = Self { home: tempdir()?, repo, distribution: None };
        app.git(&["init", "-q", "--template=", "-b", "main"])?;
        for (path, bytes) in [
            (INDEX, INDEX_FIXTURE),
            (PROTON, "version = 1\nsources = []\n"),
            (DXVK, "version = 1\nsources = []\n"),
            (VKD3D, "version = 2\nsources = []\n"),
            (MODS, "version = 1\n[games]\n"),
        ] {
            for root in [app.repo.path().to_owned(), app.home.path().join("resource")] {
                let dest = root.join(path);
                fs::create_dir_all(dest.parent().expect("资源目录"))?;
                save(&dest, bytes)?;
            }
        }
        Ok(app)
    }

    fn git(&self, args: &[&str]) -> io::Result<String> {
        // 夹具的提交身份和 Git 配置与运行者隔离。
        let output = Command::new("git")
            .current_dir(self.repo.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Resource Fixture", "-c", "user.email=resource@test.invalid"])
            .args(args)
            .output()?;
        String::from_utf8(success(output)?).map(|s| s.trim().to_owned()).map_err(io::Error::other)
    }

    fn record_snapshot(&self) -> io::Result<String> {
        // 严格控制允许登记的文件，验证该模拟仓库没有本地账本。
        self.git(&["add", "--", "resource", "Proton", "Dxvk", "Vkd3d", "Mods"])?;
        assert!(!self.git(&["ls-files"])?.contains("package.toml"));
        self.git(&["commit", "-qm", "发布测试清单"])?;
        self.git(&["rev-parse", "HEAD"])
    }

    fn command(&self) -> Command {
        // 助手从具有显式外部资源树的临时工作目录启动。
        let app = Path::new(env!("CARGO_BIN_EXE_ssmt4-linux"));
        let executable = self.distribution.as_ref().map_or_else(|| app.to_owned(), |root| root.path().join("bin/ssmt4-linux"));
        let mut cmd = Command::new(executable);
        cmd.current_dir(self.home.path())
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join("xdg"))
            .env_remove("SSMT4_DESKTOP_PORT")
            .env_remove(ssmt4_linux::RESOURCE_ENV)
            .env_remove("SSMT4_RUNTIME_SELECTION")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn update(&self, reference: &str) -> Command {
        // 目录与引用是两个独立的系统参数，保留路径原始表示。
        let mut cmd = self.command();
        cmd.args(["resource-update", "local-git"]).arg(self.repo.path()).arg(reference);
        cmd
    }

    fn check(&self) -> io::Result<Value> {
        receipt(self.command().args(["resource-update", "check-local-git"]).arg(self.repo.path()).arg("HEAD").output())
    }

    // 测试只确认预览看到的提交，不借用当前工作树或可移动分支。
    fn apply(&self, commit: &str) -> io::Result<Value> {
        receipt(self.update(commit).output())
    }

    fn status(&self) -> io::Result<Value> {
        receipt(self.command().args(["resource-update", "status"]).output())
    }

    fn active(&self, path: &str) -> PathBuf {
        // 只在测试中直接读盘，借此独立验证业务回执。
        self.home.path().join(".SSMT4-Linux/resource").join(path)
    }

    fn publish_index(&self, version: i64) -> io::Result<()> {
        // 无显式列表的独立仓库从当前提交发现子项，夹具版本由用例决定。
        save(&self.repo.path().join(INDEX), format!("version = {version}\n"))
    }
}

#[test]
fn preview_leaves_versions_untouched_and_pins_the_update() -> io::Result<()> {
    let app = App::new()?;
    let before = app.status()?;
    // 总索引同版或更旧时也要显示仓库真实版本，不能以本地账本填充。
    save(&app.repo.path().join(PROTON), "version=0\nsources=[]\n")?;
    save(&app.repo.path().join(DXVK), "version=9007199254740993\nsources=[]\n")?;
    let installed = before["resources"]["resource"].as_i64().expect("本地索引版本");
    for index in [installed, 0] {
        app.publish_index(index)?;
        app.record_snapshot()?;
        let checked = app.check()?;
        assert_eq!(
            checked["remote"],
            json!({"resource":index,"Proton":0,"Dxvk":9007199254740993_i64,"Vkd3d":before["resources"]["Vkd3d"],"Mods":before["resources"]["Mods"]})
        );
        assert_eq!(checked["available"], index == installed);
        assert_eq!(app.status()?, before);
    }
    save(&app.repo.path().join(DXVK), "version=1\nsources=[]\n")?;
    let newer_index = installed + 1;
    app.publish_index(newer_index)?;
    save(&app.repo.path().join(PROTON), "version=3\nsources=[]\n")?;
    let checked = app.record_snapshot()?;
    let offer = app.check()?;
    assert_eq!(offer["available"], true);
    assert_eq!(
        offer["remote"],
        json!({"resource":newer_index,"Proton":3,"Dxvk":1,"Vkd3d":before["resources"]["Vkd3d"],"Mods":before["resources"]["Mods"]})
    );
    assert_eq!(offer["package"], before);
    assert_eq!(app.status()?, before);
    // 检测后上游再发一版，确认更新仍使用刚展示过的提交。
    app.publish_index(newer_index + 1)?;
    app.record_snapshot()?;
    assert_eq!(offer["commit"], checked);
    success(app.update(&checked).output()?)?;
    // 旧来源不提供 Runtime。它不能删除或伪装本机已安装的独立声明。
    let mut expected = offer["remote"].clone();
    expected["Runtime"] = before["resources"]["Runtime"].clone();
    assert_eq!(app.status()?["resources"], expected);
    Ok(())
}

#[test]
fn desktop_sources_reload_and_an_old_confirmation_cannot_switch_repositories() -> io::Result<()> {
    let app = App::new()?;
    let command = |args: &[&str]| app.command().arg("resource-update").args(args).output();
    let status = || receipt(command(&["desktop-status"]));
    // 配置编辑命令返回临时 HOME 中的活动副本；分发文件保持原样。
    let path: PathBuf = serde_json::from_slice(&success(command(&["edit-sources"])?)?)?;
    app.status()?;
    let original = fs::read_to_string(&path)?;
    let header = original.split("[[sources]]").next().unwrap();
    let entry = "[[sources]]\nid='mirror'\nname='测试镜像'\ncommit_url='https://example.test/ref'\ncommit_pointer='/sha'\nfile_url='https://example.test/{commit}/{path}'\n";
    save(&path, format!("{header}{entry}"))?;
    // 桌面回执包含配置身份，允许同一个应用进程识别后续换源。
    let saved = status()?;
    assert_eq!(saved["sources"][0]["name"], "测试镜像");
    assert_eq!(saved["configuration"].as_str(), path.to_str());
    // 来源配置变化但账本版本相同，旧回执仍须在发起网络请求前失效。
    let token = saved["sources"][0]["key"].as_str().expect("来源配置摘要");
    save(&path, format!("{header}{}", entry.replace("example.test", "changed.test")))?;
    let stale = command(&["apply", "0123456789abcdef0123456789abcdef01234567", token])?;
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("来源已变更"));
    assert_ne!(status()?["sources"][0]["key"], token);
    // 总索引显式声明的空列表优先，不能悄悄恢复旧来源。
    let index = app.active(INDEX);
    save(&index, format!("{header}\nsources = []\n"))?;
    assert_eq!(status()?["sources"], json!([]));
    Ok(())
}

#[test]
fn release_retry_keeps_completed_child_and_commits_index_last() -> io::Result<()> {
    let app = App::new()?;
    let initial = app.status()?;
    // 此用例明确登记缺失的文件，以覆盖旧式显式索引中断后续跑。
    save(&app.repo.path().join(INDEX), b"version=10\nfiles=['Proton/sources.toml','Dxvk/sources.toml','Vkd3d/sources.toml']")?;
    let proton = b"version=4\nsources=[]\n";
    save(&app.repo.path().join(PROTON), proton)?;
    // 缺少第二个已登记文件会触发真实 Git 来源错误。
    fs::remove_file(app.repo.path().join(DXVK))?;
    app.record_snapshot()?;
    let failed = app.update("main").output()?;
    assert!(!failed.status.success() && failed.stdout.is_empty());
    assert!(String::from_utf8_lossy(&failed.stderr).contains(DXVK));
    let partial = app.status()?;
    assert_eq!(
        partial["resources"],
        json!({"resource":initial["resources"]["resource"],"Proton":4,"Dxvk":1,"Vkd3d":initial["resources"]["Vkd3d"],"Mods":initial["resources"]["Mods"],"Runtime":initial["resources"]["Runtime"]})
    );
    let committed = fs::read(app.active(PROTON))?;
    assert_eq!(committed, proton);
    // 同一个目标总版本可在新提交修复。Proton 同版的无效正文必须被跳过。
    save(&app.repo.path().join(PROTON), "version=4\n# 2\n# 3\nbroken [")?;
    save(&app.repo.path().join(DXVK), "version=3\nsources=[]")?;
    let commit = app.record_snapshot()?;
    let passed = app.apply("main")?;
    assert_eq!(passed["commit"], commit);
    assert_eq!(passed["changed"], true);
    assert_eq!(passed["package"], app.status()?);
    // 重启后的独立状态读取须包含先前保留的 Proton 和本轮修复的 Dxvk。
    assert_eq!(
        passed["package"]["resources"],
        json!({"resource":10,"Proton":4,"Dxvk":3,"Vkd3d":initial["resources"]["Vkd3d"],"Mods":initial["resources"]["Mods"],"Runtime":initial["resources"]["Runtime"]})
    );
    let unchanged = fs::read(app.active(PROTON))?;
    assert_eq!(unchanged, proton);
    // 活动文件经现有 UI 助手读取，较高版本和空来源均可正常使用。
    let families = app.command().args(["ui-proton", "remote"]).output()?;
    assert_eq!(serde_json::from_slice::<Value>(&success(families)?)?, json!([]));
    Ok(())
}

#[test]
fn unchanged_automatic_index_updates_existing_and_discovers_new_manifests() -> io::Result<()> {
    let app = App::new()?;
    let initial = app.status()?;
    let local = initial["resources"]["resource"].as_i64().unwrap();
    let index_bytes = fs::read(app.active(INDEX))?;
    let extra = "NewTool/sources.toml";
    fs::create_dir(app.repo.path().join("NewTool"))?;
    save(&app.repo.path().join(extra), "version=7\nsources=[]")?;
    // 被扫描到的控制目录和嵌套目录不能进入资源账本。
    for path in ["SSMT4-Linux/sources.toml", "Nested/sub/sources.toml"] {
        let file = app.repo.path().join(path);
        fs::create_dir_all(file.parent().unwrap())?;
        save(&file, "invalid")?;
    }
    app.git(&["add", "--", "NewTool", "SSMT4-Linux", "Nested"])?;
    // 已登记项依靠自己的版本号升版，总索引保持原文。
    save(&app.repo.path().join(PROTON), "version=33\nsources=[]")?;
    app.publish_index(local)?;
    let commit = app.record_snapshot()?;
    // 留在工作树的篡改须被忽略，发现和读取来自同一提交。
    save(&app.repo.path().join(extra), "invalid")?;
    let preview = app.check()?;
    assert_eq!(preview["available"], true);
    assert_eq!(preview["commit"], commit);
    assert_eq!(preview["remote"]["NewTool"], 7);
    assert_eq!(preview["statuses"]["NewTool"], "notRegistered");
    assert_eq!(preview["statuses"]["Proton"], "remoteNewer");
    assert_eq!(app.status()?, initial);
    let mut expected = initial;
    expected["resources"]["NewTool"] = json!(7);
    expected["resources"]["Proton"] = json!(33);
    assert_eq!(app.apply(&commit)?["changed"], true);
    assert_eq!(app.status()?, expected);
    assert_eq!(fs::read_to_string(app.active(extra))?, "version=7\nsources=[]");
    let active_index = fs::read(app.active(INDEX))?;
    assert_eq!(active_index, index_bytes);
    // 重启后的检测和直接应用都须幂等，两个清单均已同步。
    let checked = app.check()?;
    assert_eq!(checked["available"], false);
    assert_eq!(checked["statuses"]["Proton"], "synced");
    assert_eq!(checked["statuses"]["NewTool"], "synced");
    assert_eq!(app.apply(&commit)?["changed"], false);
    assert_eq!(app.status()?, expected);
    Ok(())
}

#[test]
fn older_or_same_explicit_index_does_not_register_new_entries() -> io::Result<()> {
    let app = App::new()?;
    let before = app.status()?;
    let local = before["resources"]["resource"].as_i64().unwrap();
    let extra = "AnotherTool/sources.toml";
    fs::create_dir(app.repo.path().join("AnotherTool"))?;
    save(&app.repo.path().join(extra), "version=0\nsources=[]")?;
    app.git(&["add", "--", extra])?;
    // 低版自动索引和同版显式索引都可展示仓库原值，但不能安装未登记项。
    for index in [format!("version={}", local - 1), format!("version={local}\nfiles=['{extra}']")] {
        save(&app.repo.path().join(INDEX), index)?;
        let commit = app.record_snapshot()?;
        let preview = app.check()?;
        assert_eq!(preview["remote"]["AnotherTool"], 0);
        assert_eq!(preview["statuses"]["AnotherTool"], "indexBlocked");
        assert_eq!(preview["available"], false);
        assert_eq!(app.apply(&commit)?["changed"], false);
        assert!(!app.active(extra).exists());
        assert_eq!(app.status()?, before);
    }
    Ok(())
}

#[test]
fn competing_cli_updates_finish_at_the_highest_committed_version() -> io::Result<()> {
    let app = App::new()?;
    app.publish_index(3)?;
    save(&app.repo.path().join(PROTON), "version=4\nsources=[]")?;
    let older = app.record_snapshot()?;
    app.publish_index(10)?;
    save(&app.repo.path().join(PROTON), "version=8\nsources=[]")?;
    let newer = app.record_snapshot()?;
    // 两个真正的进程同时初始化同一 HOME，各持不同提交；最终状态不依赖取得锁的顺序。
    let first = app.update(&older).spawn()?;
    let second = app.update(&newer).spawn()?;
    for (child, commit) in [(first, older.as_str()), (second, newer.as_str())] {
        // 退出回执报告各自固定的对象，不能被另一进程检查的引用替代。
        let receipt: Value = serde_json::from_slice(&success(child.wait_with_output()?)?)?;
        assert_eq!(receipt["commit"], commit);
    }
    let state = app.status()?;
    assert_eq!(state["resources"]["resource"], 10);
    assert_eq!(state["resources"]["Proton"], 8);
    // 两个进程退出后显式再运行旧提交，验证跨会话的降级保护。
    let skipped: Value = serde_json::from_slice(&success(app.update(&older).output()?)?)?;
    assert_eq!(skipped["changed"], false);
    assert_eq!(skipped["package"], state);
    Ok(())
}
