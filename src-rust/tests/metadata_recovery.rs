//! 只通过真实助手与临时 HOME 操作：校验不能先写默认值，计划须在发布前再次核对现场。
//! 临时目录同样承载真实布局控制文件与活动库；测试不会回退到开发者自己的档案。
#[path = "metadata/business_db.rs"]
mod business_db;
#[path = "metadata/history.rs"]
mod history;
#[path = "metadata/install_evidence.rs"]
mod install_evidence;
#[path = "metadata/personal.rs"]
mod personal;
#[path = "metadata/rebuild.rs"]
mod rebuild;
#[path = "metadata/receipts.rs"]
mod receipts;
use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
struct Home(TempDir);

impl Home {
    fn new() -> Result<Self> {
        Ok(Self(tempfile::tempdir()?))
    }
    fn root(&self) -> PathBuf {
        self.0.path().join(".SSMT4-Linux")
    }
    fn conf(&self) -> PathBuf {
        self.root().join("config/global.conf")
    }
    // 固定库不由活动配置根决定；破坏性夹具须分清两者。
    fn metadata(&self) -> PathBuf {
        self.root().join("Metadata")
    }
    // 每条命令单独启动，确保断言读取的是已发布状态而非进程内缓存。
    fn run(&self, args: &[&str], input: Option<&Value>) -> Result<Output> {
        // 只改子进程环境；同一目标内其余用例可以并行运行。
        let mut child = Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"))
            .env("HOME", self.0.path())
            .env("XDG_CONFIG_HOME", self.0.path().join("xdg"))
            .current_dir(self.0.path())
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
    fn ok(&self, args: &[&str], input: Option<&Value>) -> Result<Output> {
        let output = self.run(args, input)?;
        assert!(output.status.success(), "助手 {args:?} 应成功，实际为 {}: {}", output.status, String::from_utf8_lossy(&output.stderr));
        Ok(output)
    }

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

fn global(report: &Value) -> &Value {
    // 同一配置可能展示可信头与旧备份；检查对象固定为可信头。
    report["items"]
        .as_array()
        .expect("校验报告应包含条目数组")
        .iter()
        .find(|value| value["kind"] == "config-global" && value["source"] == "trusted")
        .expect("global.conf 的可信副本")
}

#[test]
fn writers_advance_one_key_but_external_edits_need_a_direction() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "language", "en"])?;
    let stored = fs::read_to_string(h.conf())?;
    assert!(stored.contains("language=en"));
    // 保存返回后立即检查可信头，不通过额外启动或退出补录。
    let first = h.check()?;
    let head = global(&first)["generation"].clone();
    assert_eq!(global(&first)["state"], "consistent");
    // 重复检查不属于业务保存，不能生成新代次。
    assert_eq!(global(&h.check()?)["generation"], head);
    write_fixture(h.conf(), stored.replace("language=en", "language=zh-CN"))?;
    let r = h.check()?;
    let row = global(&r);
    assert_eq!(row["state"], "changed");
    // 同一个外部修改分别选择两种方向，回读时仍走业务入口。
    h.choose_item(&r, row, "restore")?;
    h.json(&["ui-metadata", "apply"])?;
    assert_eq!(h.json(&["ui-preferences"])?["language"], "en");
    write_fixture(h.conf(), stored.replace("language=en", "language=zh-CN"))?;
    let r = h.check()?;
    h.choose_item(&r, global(&r), "accept")?;
    h.json(&["ui-metadata", "apply"])?;
    assert_eq!(h.json(&["ui-preferences"])?["language"], "zh-CN");
    // 接受当前值应产生一致的新基线，而不是仅改变活动配置。
    assert_eq!(global(&h.check()?)["state"], "consistent");
    Ok(())
}

#[test]
fn stale_plans_refuse_third_values_and_damaged_objects_do_not_reinitialize() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "theme", "light"])?;
    let v = fs::read_to_string(h.conf())?;
    write_fixture(h.conf(), v.replace("theme=light", "theme=dark"))?;
    let r = h.check()?;
    h.choose_item(&r, global(&r), "restore")?;
    let third = v.replace("theme=light", "theme=system");
    // 报告之后又写入第三值，即使仍是合法配置也不能发布旧计划。
    write_fixture(h.conf(), &third)?;
    h.reject(&["ui-metadata", "apply"])?;
    assert_eq!(fs::read_to_string(h.conf())?, third);
    h.json(&["ui-metadata", "cancel"])?;
    // 直接损坏索引当前指向的对象，区别于活动配置冲突。
    let digest = h.current_digest("config-global", "global")?.context("损坏测试需要先保存一份全局配置")?;
    let file = h.metadata().join("objects").join(digest);
    write_fixture(&file, b"damaged")?;
    assert_eq!(h.check()?["mode"], "recovery");
    h.reject(&[])?;
    assert_eq!(read_fixture(file)?, b"damaged");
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
    // 原目录仍存在不代表可以经由固定位置的替代链接访问。
    symlink(&saved, h.metadata())?;
    assert_eq!(h.check()?["mode"], "recovery");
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
    let c = h.root().join("config");
    fs::create_dir_all(&c)?;
    // 密钥文件虽与受管配置同目录，也不应随着配置进入对象库。
    for name in ["github.token", "nexus.token"] {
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
