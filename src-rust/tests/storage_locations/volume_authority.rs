//! 活动根的路径保持不变，只交换其目录或挂载；固定控制与恢复资料始终留在独立 HOME。
use super::{CONTROL, command, identity, plan, reply, run, sample, seed};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

#[path = "volume_authority_baseline.rs"]
mod baseline;
use baseline::{old_database, window};

const SHARED_MEMORY: &str = "/dev/shm";
const DATABASE: &str = "ssmt4.sqlite3";
const CHANGED: &str = "STORAGE_VOLUME_CHANGED";
const NAMESPACE_VOLUME: &str = "SSMT4_TEST_VOLUME_AUTHORITY_MOUNT";

const PARENT_MOUNT_NAMESPACE: &str = "SSMT4_TEST_VOLUME_AUTHORITY_PARENT_NS";

// 主根与独立配置根使用相同路径替换，但授权证据来自不同的登记链。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Root {
    Data,
    Config,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attempt {
    EmptyDatabase,
    OldDatabase,
    DatabaseStatus,
    DatabaseVerify,
    SaveToken,
    ClearToken,
    ReadPreferences,
    SavePreferences,
    DownloadHost,
    Bootstrap,
    Window,
}

type Scenario = (Attempt, &'static [&'static str]);
// 每个首次触碰 B 的业务入口使用新的 HOME，数组顺序不是一轮会话中的执行顺序。
const ATTEMPTS: [Scenario; 11] = [
    (Attempt::EmptyDatabase, &["db", "migrate"]),
    (Attempt::OldDatabase, &["db", "migrate"]),
    (Attempt::DatabaseStatus, &["db", "status"]),
    (Attempt::DatabaseVerify, &["db", "verify"]),
    (Attempt::SaveToken, &["ui-preferences", "github-token", "save"]),
    (Attempt::ClearToken, &["ui-preferences", "github-token", "clear"]),
    (Attempt::ReadPreferences, &["ui-preferences"]),
    (Attempt::SavePreferences, &["ui-preferences", "language", "zh-CN"]),
    (Attempt::DownloadHost, &["download-center-host"]),
    (Attempt::Bootstrap, &["storage-bootstrap"]),
    (Attempt::Window, &[]),
];

// 固定控制索引及恢复库不随主数据根迁移，可以在替换后独立核对。
struct Layout {
    home: TempDir,
    fixed: PathBuf,
    data: PathBuf,
    config: PathBuf,
}

impl Layout {
    fn new(base: &Path, swapped: Root) -> Result<Self> {
        let home = tempfile::tempdir_in(base)?;
        // 使用正式引导建立真实的初始信任，不能仅在夹具里拼出活动索引。
        let fixed = seed(home.path())?;
        let data = home.path().join("active-data");
        fs::create_dir(&data)?;
        plan(home.path(), "data", &data)?;
        // 测主根时配置继承该根；测配置时通过真正的迁移签发独立配置根。
        let config = if swapped == Root::Config {
            let path = home.path().join("active-config");
            fs::create_dir(&path)?;
            plan(home.path(), "config", &path)?;
            path
        } else {
            data.join("config")
        };
        // 核对迁移确实选择了目标路径，再建立后续比对的区分字节。
        let active = reply(home.path(), &["storage-bootstrap"])?;
        assert_eq!(active["active"]["data"], json!(data));
        assert_eq!(active["active"]["config"], json!(config));
        assert!(active["error"].is_null(), "{active}");
        // 凭据和浏览器内容都是源盘独有的哨兵，不能从替代盘推断原值。
        sample(config.join("github.token"), "original_fixture_token")?;
        sample(data.join("electron/Preferences"), r#"{"source":"original"}"#)?;
        Ok(Self { home, fixed, data, config })
    }

    fn index(&self) -> PathBuf {
        self.home.path().join(CONTROL).join("locations.json")
    }
}

// 快照既比较完整目录清单，也保留逐文件原字节，捕捉锁、备份、临时文件和伴随日志。
type Tree = BTreeMap<PathBuf, Option<Vec<u8>>>;
fn tree(root: &Path) -> io::Result<Tree> {
    fn visit(root: &Path, dir: &Path, entries: &mut Tree) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let key = path.strip_prefix(root).expect("目录清单的条目必须位于夹具内").to_owned();
            // 目录和文件都记录；空目录也是业务入口可能造成的可见写入。
            let kind = entry.file_type()?;
            if kind.is_dir() {
                entries.insert(key, None);
                visit(root, &path, entries)?;
            } else {
                assert!(kind.is_file(), "夹具中不应出现链接或特殊文件：{}", path.display());
                let bytes = fs::read(path)?;
                entries.insert(key, Some(bytes));
            }
        }
        Ok(())
    }
    let mut entries = Tree::new();
    visit(root, root, &mut entries)?;
    Ok(entries)
}

fn unchanged(root: &Path, before: &Tree) -> io::Result<()> {
    // 先比较文件集合，再按路径核对原件，不能以同样大小掩盖替换。
    let after = tree(root)?;
    assert_eq!(after.keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>(), "清单发生变化：{}", root.display());
    for (path, bytes) in before {
        assert!(after.get(path) == Some(bytes), "原件发生变化：{}", root.join(path).display());
    }
    Ok(())
}

type Head = (String, String, i64, Option<String>, Option<String>);
fn heads(fixed: &Path) -> Result<Vec<Head>> {
    // 同时保存当前与上一代摘要，防止布局重新认证却未改业务文件时漏报。
    let db = reading(&fixed.join("Metadata/index.sqlite3"))?;
    let mut query = db.prepare("SELECT kind,key,generation,current,previous FROM heads ORDER BY kind,key")?;
    Ok(query.query_map([], |row| row.try_into())?.collect::<rusqlite::Result<_>>()?)
}

fn reading(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

fn success(output: Output) -> Output {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    output
}

fn reject(home: &Path, args: &[&str], input: Option<&[u8]>) -> Result<()> {
    // 使用桌面助手既有回执协议，不按可翻译文案判断是否命中卷身份门禁。
    let mut command = command(home);
    command.args(args).env("SSMT4_NATIVE_LOG_PIPE", "1").env("SSMT4_OPERATION_ID", "f2bccb40-6164-4eb2-be15-65748739827f");
    let output = if let Some(input) = input {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        // 拒绝可能在读正文之前发生，但仍须收回真实子进程并核对两个错误。
        let written = child.stdin.take().expect("令牌输入管道").write_all(input);
        let output = child.wait_with_output()?;
        written?;
        output
    } else {
        command.output()?
    };
    // 不匹配 stderr 中的敏感内容，只验证结构化卷状态。
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{args:?}: {stderr}");
    let issue = stderr.lines().filter_map(|row| serde_json::from_str::<Value>(row).ok()).find(|row| row["kind"] == "businessError");
    assert_eq!(issue.context(format!("{args:?} 未返回业务错误：{stderr}"))?["errorCode"], CHANGED, "{args:?}: {stderr}");
    Ok(())
}

fn populate(what: Attempt, (swapped, root): (Root, &Path), original: &Path) -> Result<()> {
    // 两种位置共用等价配置树；无数据库的替代物保留为空，不预先替业务入口建库。
    let config = if swapped == Root::Data { root.join("config") } else { root.to_owned() };
    match what {
        Attempt::OldDatabase | Attempt::DatabaseStatus | Attempt::DatabaseVerify | Attempt::Window => {
            fs::create_dir_all(&config)?;
            old_database(&config.join(DATABASE), original)?;
        }
        Attempt::SaveToken | Attempt::ClearToken => {
            // 写入和清除命令都不能持有替代卷上看似合法的凭据。
            fs::create_dir_all(&config)?;
            sample(config.join("github.token"), "replacement_fixture_token")?;
            fs::set_permissions(config.join("github.token"), fs::Permissions::from_mode(0o600))?;
        }
        Attempt::ReadPreferences | Attempt::SavePreferences => {
            // 可迁移的旧配置让拒绝归因于卷身份，而不是版本语法错误。
            fs::create_dir_all(&config)?;
            sample(config.join("global.conf"), "version=1\nlocale=zh-CN\ncustom=original bytes\n")?;
        }
        _ => (),
    }
    if what == Attempt::Window && swapped == Root::Data {
        // 窗口不能用同名浏览器目录代替经授权的原档案。
        fs::create_dir(root.join("electron"))?;
        sample(root.join("electron/Preferences"), r#"{"source":"replacement"}"#)?;
    }
    Ok(())
}

fn first_command(layout: &Layout, swapped: Root, (what, args): Scenario) -> Result<()> {
    let home = layout.home.path();
    if what != Attempt::Window {
        // 只有保存令牌使用标准输入，其他路径仍使用真实的无正文协议。
        let input = (what == Attempt::SaveToken).then_some(&b"denied_fixture_token"[..]);
        return reject(home, args, input);
    }
    let hello = window(home)?;
    assert_eq!(hello["databaseReady"], false, "{hello}");
    // 只替换配置根时与浏览器档案无关；替换主根时必须回退到本轮的临时档案。
    if swapped == Root::Data {
        assert_eq!(hello["mode"], "recovery", "{hello}");
        assert_eq!(hello["observeBrowser"], false, "{hello}");
        assert_ne!(hello["profile"], json!(layout.data.join("electron")));
    }
    Ok(())
}

fn check_case((base, volume): (&Path, Option<&Path>), swapped: Root, scenario: Scenario) -> Result<()> {
    let what = scenario.0;
    let layout = Layout::new(base, swapped)?;
    let home = layout.home.path();
    let (active, database) = if swapped == Root::Data { (&layout.data, "config/ssmt4.sqlite3") } else { (&layout.config, DATABASE) };
    // 引导场景先安排真实待迁移布局，然后换掉仍是活动状态的来源。
    let target = if what == Attempt::Bootstrap {
        let target = tempfile::tempdir_in(volume.unwrap_or(home))?;
        assert_eq!(plan(home, "data", target.path())?["pending"], true);
        Some(target)
    } else {
        None
    };
    // 保存索引及可信头，拒绝同时要保全目录内容和布局授权。
    let index = fs::read(layout.index())?;
    let before_heads = heads(&layout.fixed)?;
    let old_generation = layout_generation(&before_heads);
    let parked = home.join("original");
    let original_db = parked.join(database);
    let (original_id, foreign) = replace_root(active, &parked, volume)?;
    // 准备好真实但身份不同的替代卷之后才记录基线，避免把夹具自身的写入算为错误。
    populate(what, (swapped, active), &original_db)?;
    let original = tree(&parked)?;
    let replacement = tree(active)?;
    // 独立配置根被替换时，健康数据根也不得因为拒绝或回退而改变。
    let unaffected = if swapped == Root::Config { Some(tree(&layout.data)?) } else { None };

    // 每个命令在各自的 HOME 中第一个接触 B；不先运行会触发恢复检查的命令。
    first_command(&layout, swapped, scenario)?;
    unchanged(active, &replacement)?;
    unchanged(&parked, &original)?;
    if let Some(unaffected) = unaffected.as_ref() {
        unchanged(&layout.data, unaffected)?;
    }
    assert_eq!(heads(&layout.fixed)?, before_heads);
    let after = fs::read(layout.index())?;
    // 引导可有效持久化失败回执，但不允许改签正在等待的迁移计划。
    if let Some(target) = &target {
        check_pending(&index, &after, target.path())?;
    } else {
        assert_eq!(after, index, "被拒绝的业务入口不应改写固定位置索引");
    }

    restore_root(active, &parked, foreign.is_some())?;
    assert_eq!(identity(active)?, original_id);
    // 原 inode 重新可见后只读操作应自然恢复，不迁移也不补种策略。
    assert_eq!(reply(home, &["ui-preferences"])?["language"], "en");
    let token = fs::read(layout.config.join("github.token"))?;
    assert_eq!(token, b"original_fixture_token");
    let index = fs::read(layout.index())?;
    assert_eq!(index, after, "重连和普通配置读取不能重放迁移");
    if let Some(target) = target {
        resume_pending(&layout, target.path(), old_generation)?;
    }
    Ok(())
}

fn replace_root(active: &Path, parked: &Path, volume: Option<&Path>) -> Result<((u64, u64), Option<TempDir>)> {
    let original = identity(active)?;
    // 移走目录而非复制，后续才能准确恢复原先获准的 inode。
    let moved = fs::rename(active, parked);
    moved?;
    fs::create_dir(active)?;
    let foreign = volume.map(tempfile::tempdir_in).transpose()?;
    if let Some(foreign) = &foreign {
        success(Command::new("mount").args(["--no-mtab", "--bind"]).arg(foreign.path()).arg(active).output()?);
        assert_eq!(identity(active)?, identity(foreign.path())?);
    }
    // 两条分支分别覆盖同卷和跨卷，不能让一个无效挂载默默落回另一条路径。
    let replacement = identity(active)?;
    assert_ne!(original, replacement);
    assert_eq!(original.0 != replacement.0, foreign.is_some(), "同卷目录交换和跨文件系统挂载不可混用");
    Ok((original, foreign))
}

fn restore_root(active: &Path, parked: &Path, mounted: bool) -> Result<()> {
    // 先归还挂载视图，再删除夹具的空路径并放回原目录。
    if mounted {
        success(Command::new("umount").arg("--no-mtab").arg(active).output()?);
    }
    fs::remove_dir_all(active)?;
    let moved = fs::rename(parked, active);
    moved?;
    Ok(())
}

fn resume_pending(layout: &Layout, target: &Path, old_generation: i64) -> Result<()> {
    // 只有用户意义上的重新引导才激活原计划，必须使用原件而不是替代盘的内容。
    let home = layout.home.path();
    let published = reply(home, &["storage-bootstrap"])?;
    assert_eq!(published["pending"], false, "{published}");
    assert!(published["error"].is_null(), "{published}");
    assert_eq!(published["active"]["data"], json!(target));
    let preferences = fs::read(target.join("electron/Preferences"))?;
    assert_eq!(preferences, br#"{"source":"original"}"#);
    assert_eq!(layout_generation(&heads(&layout.fixed)?), old_generation + 1);
    success(run(home, &["db", "verify"])?);
    Ok(())
}

fn check_pending(before: &[u8], after: &[u8], target: &Path) -> Result<()> {
    // 错误诊断可以更新，待办的目标、授权根和活动位置必须保持原样。
    let before: Value = serde_json::from_slice(before)?;
    let after: Value = serde_json::from_slice(after)?;
    assert_eq!(after["error_code"], CHANGED);
    assert!(before["pending"].is_object());
    for field in ["pending", "active", "roots"] {
        assert_eq!(after[field], before[field], "拒绝后不得发布或重签待迁移布局：{field}");
    }
    assert!(tree(target)?.is_empty(), "目标上不应有迁移的目录、标记或临时文件");
    Ok(())
}

fn layout_generation(heads: &[Head]) -> i64 {
    heads.iter().find(|(kind, key, _, _, _)| kind == "layout" && key == "active").expect("原布局必须有可信头").2
}

#[test]
fn same_filesystem_replacement_rejects_every_first_writer() -> Result<()> {
    run_matrix(Path::new(SHARED_MEMORY), None, "同卷换根")
}

fn run_matrix(base: &Path, volume: Option<&Path>, context: &str) -> Result<()> {
    // 每一种操作分别在两种根的替换前提下作本轮第一次打开。
    for role in [Root::Data, Root::Config] {
        for scenario in ATTEMPTS {
            let attempt = scenario.0;
            check_case((base, volume), role, scenario).with_context(|| format!("{context}：{role:?} {attempt:?}"))?;
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires unprivileged user and mount namespaces; run explicitly to check real cross-filesystem replacement"]
fn cross_filesystem_mount_replacement_rejects_every_first_writer() -> Result<()> {
    if let Some(volume) = std::env::var_os(NAMESPACE_VOLUME) {
        let parent = std::env::var_os(PARENT_MOUNT_NAMESPACE).context("缺少父挂载命名空间")?;
        assert_ne!(fs::read_link("/proc/self/ns/mnt")?.as_os_str(), parent.as_os_str(), "挂载只能在私有命名空间内执行");
        let volume = Path::new(&volume);
        let base = volume.parent().context("私有挂载缺少外层目录")?;
        assert_ne!(identity(base)?.0, identity(volume)?.0, "必须成功挂载独立文件系统");
        return run_matrix(base, Some(volume), "跨卷挂载替换");
    }
    // 子进程在隔离命名空间中重复同一个过滤后的测试。
    let workspace = tempfile::tempdir_in(SHARED_MEMORY)?;
    let volume = workspace.path().join("volume");
    fs::create_dir(&volume)?;
    // 不需要 sudo，不改变宿主挂载；命名空间退出后内核释放所有临时挂载。
    let output = Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "--propagation", "private", "--", "sh", "-ec"])
        .arg("mount -n -t tmpfs -o size=64m,mode=0700 tmpfs \"$SSMT4_TEST_VOLUME_AUTHORITY_MOUNT\"; exec \"$@\"")
        .arg("sh")
        .arg(std::env::current_exe()?)
        .args(["--ignored", "--exact", "volume_authority::cross_filesystem_mount_replacement_rejects_every_first_writer"])
        .env(NAMESPACE_VOLUME, volume)
        .env(PARENT_MOUNT_NAMESPACE, fs::read_link("/proc/self/ns/mnt")?)
        .output()
        .context("启动 unshare 私有用户/挂载命名空间")?;
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    // 不能让错误的 harness 过滤器把零测试的成功退出误判成挂载验收。
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    Ok(())
}
