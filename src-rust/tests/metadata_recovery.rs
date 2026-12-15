//! 只通过真实助手与临时 HOME 操作：校验不能先写默认值，计划须在发布前再次核对现场。
//! 临时目录同样承载真实布局控制文件与活动库；测试不会回退到开发者自己的档案。
#[path = "metadata/browser_startup.rs"]
mod browser_startup;
#[path = "metadata/business_db.rs"]
mod business_db;
#[path = "metadata/cached_report.rs"]
mod cached_report;
#[path = "metadata/config_consent.rs"]
mod config_consent;
mod config_document;
#[path = "metadata/config_fixture.rs"]
mod config_fixture;
#[path = "metadata/diagnostic_report.rs"]
mod diagnostic_report;
#[path = "metadata/history.rs"]
mod history;
#[path = "metadata/install_evidence.rs"]
mod install_evidence;
#[path = "metadata/packaged_resources/mod.rs"]
mod packaged_resources;
#[path = "metadata/personal.rs"]
mod personal;
#[path = "metadata/plan_progress.rs"]
mod plan_progress;
#[path = "metadata/portable_settings.rs"]
mod portable_settings;
#[path = "metadata/previous.rs"]
mod previous;
#[path = "metadata/publication.rs"]
mod publication;
#[path = "metadata/rebuild.rs"]
mod rebuild;
#[path = "metadata/receipts.rs"]
mod receipts;
#[path = "metadata/safe_repair.rs"]
mod safe_repair;
#[path = "metadata/truncated_config.rs"]
mod truncated_config;
#[path = "metadata/volume.rs"]
mod volume;
use anyhow::Context;
use config_fixture::{edit, home_games, replace_first_game};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
// 临时目录须活到最后一次独立读回；可执行路径允许场景安装自己的桌面布局。
struct Home(TempDir, PathBuf);

#[test]
#[ignore = "需以非 root 用户显式运行，内核须允许私有用户和挂载命名空间"]
fn read_only_mount_blocks_saves_and_preserves_recovery_phase() -> Result {
    let work = tempfile::tempdir()?;
    let output = Command::new("unshare")
        .args(["--user", "--map-current-user", "--keep-caps", "--mount", "--propagation", "private", "--", "python3", "-IB"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures/support/readonly_mount.py"))
        .arg(work.path())
        .arg(env!("CARGO_BIN_EXE_ssmt4-linux"))
        .arg(fs::read_link("/proc/self/ns/mnt")?)
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[test]
#[ignore = "需以非 root 用户显式运行，内核须允许私有用户和挂载命名空间"]
fn target_space_blocks_mixed_recovery_without_losing_progress() -> Result {
    let work = tempfile::tempdir()?;
    let output = Command::new("unshare")
        .args(["--user", "--map-current-user", "--keep-caps", "--mount", "--propagation", "private", "--", "python3", "-IB"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures/support/target_space_mount.py"))
        .arg(work.path())
        .arg(env!("CARGO_BIN_EXE_ssmt4-linux"))
        .arg(fs::read_link("/proc/self/ns/mnt")?)
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

fn ac014_space(case: &str) -> Result {
    let work = tempfile::tempdir()?;
    let output = Command::new("unshare")
        .args(["--user", "--map-current-user", "--keep-caps", "--mount", "--propagation", "private", "--", "python3", "-IB"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures/support/ac014_space.py"))
        .arg(work.path())
        .arg(env!("CARGO_BIN_EXE_ssmt4-linux"))
        .arg(fs::read_link("/proc/self/ns/mnt")?)
        .arg(case)
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[test]
#[ignore = "需以非 root 用户显式运行，内核须允许私有用户和挂载命名空间"]
fn resource_volume_space_blocks_mixed_recovery_before_database_commit() -> Result {
    ac014_space("resources")
}

#[test]
#[ignore = "需以非 root 用户显式运行，内核须允许私有用户和挂载命名空间"]
fn sqlite_full_leaves_whole_database_rebuild_queued_for_retry() -> Result {
    ac014_space("sqlite")
}

impl Home {
    fn new() -> Result<Self> {
        Ok(Self(tempfile::tempdir()?, PathBuf::from(env!("CARGO_BIN_EXE_ssmt4-linux"))))
    }
    // 只建立正式的根身份，不预先播种恢复点；随后可在这个已授权卷上布置历史文件。
    fn bind_roots(&self) -> Result {
        self.ok(&["ui-preferences", "github-token"], None).map(drop)
    }
    fn root(&self) -> PathBuf {
        self.0.path().join(".SSMT4-Linux")
    }
    fn profile(&self) -> PathBuf {
        self.0.path().join(".local/share/ssmt4-linux/electron")
    }
    // 默认配置路径只供未迁卷的场景使用；迁卷场景从布局回执读取活动路径。
    fn conf(&self) -> PathBuf {
        self.root().join("config/global.conf")
    }
    // 固定库不由活动配置根决定；破坏性夹具须分清两者。
    fn metadata(&self) -> PathBuf {
        self.root().join("Metadata")
    }
    fn command(&self) -> Command {
        // 只改子进程环境；同一目标内其余用例可以并行运行。
        let mut command = Command::new(&self.1);
        command
            .env_remove("SSMT4_WORKTREE_RESOURCES")
            .env("HOME", self.0.path())
            .env_remove("XDG_DATA_HOME")
            .env("XDG_CONFIG_HOME", self.0.path().join("xdg"))
            .current_dir(self.0.path());
        command
    }
    // 每条命令单独启动，确保断言读取的是已发布状态而非进程内缓存。
    fn run(&self, args: &[&str], input: Option<&Value>) -> Result<Output> {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("启动测试助手 {args:?}"))?;
        // 命令会在真实辅助进程解析请求；测试不注入应用内部状态。
        let sent = input.map(|value| -> anyhow::Result<()> {
            let stdin = child.stdin.as_mut().context("测试助手未分配标准输入")?;
            serde_json::to_writer(stdin, value).context("提交助手 JSON 请求")
        });
        // 计划读取到 EOF 才处理请求；发送失败时也收割子进程并保留诊断。
        drop(child.stdin.take());
        let output = child.wait_with_output().with_context(|| format!("等待测试助手 {args:?}"))?;
        sent.transpose().with_context(|| format!("助手 {args:?} 未收完请求: {}", String::from_utf8_lossy(&output.stderr)))?;
        Ok(output)
    }
    // 成功路径保留原始输出，协议夹具需要区分 JSON 回执与标准错误。
    fn ok(&self, args: &[&str], input: Option<&Value>) -> Result<Output> {
        let output = self.run(args, input)?;
        assert!(output.status.success(), "助手 {args:?} 应成功，实际为 {}: {}", output.status, String::from_utf8_lossy(&output.stderr));
        Ok(output)
    }

    // 此夹具只核对退出失败；需要验证特定拒绝原因的场景直接检查 run 的输出。
    fn reject(&self, args: &[&str]) -> Result {
        let output = self.run(args, None)?;
        assert!(!output.status.success(), "助手 {args:?} 应拒绝写入，实际输出: {}", String::from_utf8_lossy(&output.stdout));
        Ok(())
    }
    fn json(&self, args: &[&str]) -> Result<Value> {
        let output = self.ok(args, None)?;
        // 成功退出与回执格式是两个条件，纯文本输出不能冒充宿主回执。
        Ok(serde_json::from_slice(&output.stdout).with_context(|| format!("助手 {args:?} 未返回合法 JSON"))?)
    }
    fn check(&self) -> Result<Value> {
        self.json(&["ui-metadata", "check"])
    }
    fn choose(&self, r: &Value, id: &str, action: &str) -> Result {
        self.ok(&["ui-metadata", "plan"], Some(&json!({"reportId":r["reportId"],"items":[{"id":id,"action":action}]})))?;
        Ok(())
    }

    // 宿主给出的 id 才是计划的输入，不能用业务路径或键直接替代。
    fn choose_item(&self, report: &Value, item: &Value, action: &str) -> Result {
        let id = item["id"].as_str().with_context(|| format!("恢复条目缺少 id: {item}"))?;
        self.choose(report, id, action)
    }

    // 断言只读可信头；不能借打开索引创建一个本该缺失的空库。
    fn index(&self) -> Result<Connection> {
        let path = self.metadata().join("index.sqlite3");
        let index = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("只读打开恢复索引 {}", path.display()))?;
        Ok(index)
    }

    // 检查恢复幂等性时必须同时比较前代、头和代次，不能只看活动摘要。
    fn head_versions(&self, kind: &str, key: &str) -> Result<(String, Option<String>, i64)> {
        let sql = "SELECT current,previous,generation FROM heads WHERE kind=? AND key=?";
        Ok(self.index()?.query_row(sql, (kind, key), |row| row.try_into())?)
    }

    // 重发同一份用户确认，不根据下一次检查重新生成请求。
    fn repeat_selection(&self, request: &Value, progress: &Value) -> Result {
        let output = self.run(&["ui-metadata", "plan"], Some(request))?;
        if output.status.success() {
            assert_eq!(serde_json::from_slice::<Value>(&output.stdout)?["planProgress"], *progress);
        } else {
            let reason = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{reason}");
            assert!(reason.contains("已有待办") || reason.contains("报告已过期"), "{reason}");
        }
        assert_eq!(self.json(&["ui-metadata", "status"])?["planProgress"], *progress);
        Ok(())
    }

    // 明确删除的头返回 None；记录缺失仍是查询错误，不能混成删除。
    fn current_digest(&self, kind: &str, key: &str) -> Result<Option<String>> {
        let index = self.index()?;
        let sql = "SELECT current FROM heads WHERE kind=?1 AND key=?2";
        let digest = index.query_row(sql, (kind, key), |row| row.get("current"));
        Ok(digest.with_context(|| format!("查找当前可信对象摘要 {kind}/{key}"))?)
    }
}

fn write_fixture(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> Result {
    let path = path.as_ref();
    let written = fs::write(path, bytes);
    Ok(written.with_context(|| format!("写入现场夹具 {}", path.display()))?)
}

fn read_fixture(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let path = path.as_ref();
    let bytes = fs::read(path).with_context(|| format!("读取现场夹具 {}", path.display()))?;
    Ok(bytes)
}

fn move_fixture(source: impl AsRef<Path>, target: impl AsRef<Path>) -> Result {
    let (source, target) = (source.as_ref(), target.as_ref());
    // 同卷改名保留 inode，不能用字节复制来模拟移开原件。
    let moved = fs::rename(source, target);
    Ok(moved.with_context(|| format!("移动夹具 {} 到 {}", source.display(), target.display()))?)
}

// 注册真实 inode 和内容摘要，模拟升级前已经发布的旧对象。
fn legacy_object(h: &Home, index: &Connection, value: &Value) -> Result<String> {
    let bytes = serde_json::to_vec(value)?;
    let digest = Sha256::digest(&bytes).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let file = h.metadata().join("objects").join(&digest);
    write_fixture(&file, bytes)?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    let stat = fs::metadata(file)?;
    // 与正式对象目录一样，在 SQLite 的有符号整数中保留设备号和 inode 的原始位。
    let signed = |value: u64| i64::from_ne_bytes(value.to_ne_bytes());
    let inserted = index.execute("INSERT INTO objects(digest,dev,ino) VALUES(?,?,?)", (&digest, signed(stat.dev()), signed(stat.ino())));
    assert_eq!(inserted.context("登记旧对象的内容和 inode")?, 1);
    Ok(digest)
}

#[test]
fn writers_advance_one_key_but_external_edits_need_a_direction() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "home-games", "select", "first"])?;
    h.json(&["ui-preferences", "language", "en"])?;
    let stored = fs::read_to_string(h.conf())?;
    let fields = config_document::parse(&stored)?;
    assert_eq!(fields["home_game_ids"].as_str(), Some("first"));
    assert_eq!(fields["language"].as_str(), Some("en"));
    // 保存返回后立即检查可信头，不通过额外启动或退出补录。
    let first = h.check()?;
    let head = home_games(&first)["generation"].clone();
    assert_eq!(home_games(&first)["state"], "consistent");
    // 重复检查不属于业务保存，不能生成新代次。
    assert_eq!(home_games(&h.check()?)["generation"], head);
    let changed = edit(&replace_first_game(&stored, "second"), "language", ("en", "zh-CN"));
    write_fixture(h.conf(), &changed)?;
    let r = h.check()?;
    let row = home_games(&r);
    assert_eq!(row["state"], "changed");
    // 同一个外部修改分别选择两种方向，回读时仍走业务入口。
    h.choose_item(&r, row, "restore")?;
    h.json(&["ui-metadata", "apply"])?;
    assert_eq!(h.json(&["ui-preferences", "home-games"])?["selected"], "first");
    assert_eq!(h.json(&["ui-preferences"])?["language"], "zh-CN");
    write_fixture(h.conf(), &changed)?;
    let r = h.check()?;
    h.choose_item(&r, home_games(&r), "accept")?;
    h.json(&["ui-metadata", "apply"])?;
    assert_eq!(h.json(&["ui-preferences", "home-games"])?["selected"], "second");
    // 接受当前值应产生一致的新基线，而不是仅改变活动配置。
    assert_eq!(home_games(&h.check()?)["state"], "consistent");
    Ok(())
}

#[test]
fn stale_plans_refuse_third_values_and_damaged_objects_do_not_reinitialize() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "home-games", "select", "first"])?;
    let v = fs::read_to_string(h.conf())?;
    write_fixture(h.conf(), replace_first_game(&v, "second"))?;
    let r = h.check()?;
    h.choose_item(&r, home_games(&r), "restore")?;
    let third = replace_first_game(&v, "third");
    // 报告之后又写入第三值，即使仍是合法配置也不能发布旧计划。
    write_fixture(h.conf(), &third)?;
    h.reject(&["ui-metadata", "apply"])?;
    assert_eq!(fs::read_to_string(h.conf())?, third);
    h.json(&["ui-metadata", "cancel"])?;
    // 直接损坏索引当前指向的对象，区别于活动配置冲突。
    let digest = h.current_digest("config-home-games", "global")?.context("损坏测试需要可信游戏关联")?;
    let file = h.metadata().join("objects").join(digest);
    write_fixture(&file, b"damaged")?;
    assert_eq!(h.check()?["mode"], "recovery");
    h.ok(&[], None)?;
    assert_eq!(read_fixture(file)?, b"damaged");
    Ok(())
}

#[test]
fn retired_preferences_are_not_seeded_or_compared_and_save_without_metadata() -> Result {
    let h = Home::new()?;
    h.bind_roots()?;
    write_fixture(h.conf(), "version=2\nlanguage=en\ntheme=dark\n")?;
    let policy = h.root().join("config/log-storage.json");
    write_fixture(&policy, b"{")?;
    h.ok(&[], None)?;
    let count: i64 = h.index()?.query_row("SELECT count(*) FROM heads WHERE kind IN ('config-global','log-storage')", [], |r| r.get(0))?;
    assert_eq!(count, 0);
    // 损坏的普通策略文件不是恢复项，校验也不会替日志写者重写它。
    let ready = h.check()?;
    assert_eq!(ready["mode"], "normal");
    let items = ready["items"].as_array().context("校验报告缺少条目")?;
    assert!(items.iter().all(|r| r["kind"] != "config-global" && r["kind"] != "log-storage"));
    // 标记仍在但恢复库已失联；只改普通偏好仍须发布到原业务文件。
    move_fixture(h.metadata(), h.0.path().join("old-meta"))?;
    assert_eq!(h.json(&["ui-preferences", "theme", "light"])?["theme"], "light");
    assert!(!h.metadata().exists());
    assert_eq!(read_fixture(policy)?, b"{");
    Ok(())
}

#[test]
fn missing_marker_target_and_unmanaged_names_never_get_adopted() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    let saved = h.0.path().join("old-meta");
    // 固定库曾经初始化；移开后只保留控制目录中的标识。
    move_fixture(h.metadata(), &saved)?;
    assert_eq!(h.check()?["mode"], "recovery");
    assert!(!h.metadata().exists());
    h.ok(&[], None)?;
    assert!(!h.metadata().exists());
    // 原目录仍存在不代表可以经由固定位置的替代链接访问。
    symlink(&saved, h.metadata())?;
    assert_eq!(h.check()?["mode"], "recovery");
    h.ok(&[], None)?;
    assert!(fs::symlink_metadata(h.metadata())?.is_symlink());
    // 另起一个没有标识的 HOME，遇到用户自有目录也不能接管。
    let h = Home::new()?;
    fs::create_dir_all(h.metadata())?;
    write_fixture(h.metadata().join("mine"), b"mine")?;
    h.reject(&[])?;
    assert!(!h.metadata().join("index.sqlite3").exists());
    assert_eq!(read_fixture(h.metadata().join("mine"))?, b"mine");
    Ok(())
}

#[test]
fn baseline_excludes_credentials_external_links_and_game_body() -> Result {
    let h = Home::new()?;
    h.bind_roots()?;
    let c = h.root().join("config");
    // 密钥文件虽与受管配置同目录，也不应随着配置进入对象库。
    for name in ["github.token", "nexus.token", "retired-source.token"] {
        write_fixture(c.join(name), "secret-fixture-not-an-auth-token")?;
    }
    let game = h.root().join("Game/8000000000000001");
    fs::create_dir_all(&game)?;
    let body = game.join("body.bin");
    let mut f = fs::File::create(&body).context("创建稀疏游戏正文件")?;
    f.write_all(b"game-body-fixture")?;
    // 稀疏大文件检验恢复对象的大小上限，不消耗实际游戏安装空间。
    f.set_len(1 << 30)?;
    // 链接不授予对象库读取或认领其目标的权限。
    symlink(&body, h.root().join("outside"))?;
    h.ok(&[], None)?;
    let report = h.check()?;
    assert_eq!(report["mode"], "normal", "已有密钥不应导致启动告警");
    let rows = report["items"].as_array().context("缺少异常处理报告项目")?;
    for key in ["GitHub token", "nexus.token", "retired-source.token"] {
        let row = rows.iter().find(|row| row["kind"] == "credential" && row["key"] == key).context("缺少凭据排除提示")?;
        assert_eq!(row["state"], "excluded");
        assert_eq!(row["actions"], json!([]));
    }
    // 逐个检查真实内容对象；只检查索引文本会漏掉二进制正文。
    for file in fs::read_dir(h.metadata().join("objects"))? {
        let file = file?;
        let stat = file.metadata()?;
        assert!(stat.len() < 1 << 20, "恢复对象包含大型正文: {:?}", file.path());
        let bytes = read_fixture(file.path())?;
        for text in [b"secret-fixture-not-an-auth-token".as_slice(), b"game-body-fixture"] {
            assert!(!bytes.windows(text.len()).any(|w| w == text), "私密字节进入 {:?}", file.path());
        }
        assert_eq!(stat.mode() & 0o777, 0o600);
    }
    // 即使对象自身为 0600，目录也不得允许其他用户枚举对象摘要。
    assert_eq!(h.metadata().metadata()?.permissions().mode() & 0o777, 0o700);
    Ok(())
}
