//! 工作区和外部正文都在测试子进程自己的临时 HOME，不读取当前用户数据。
//! 保留实际文件树来核对源、映射和受管收据三个位置没有被混写。

use super::*;
use crate::server::task_cache;
use rusqlite::{Connection, params};
use std::{env, fs, os::unix::fs::symlink, process::Command};

mod native;
mod recovery_tests;

type Test = Result<(), Box<dyn std::error::Error>>;
const GAME: &str = "fixture";
const FOLDER: &str = "示例游戏";
const ENTRY: &str = "Client/Bin/Game.exe";

// HOME 只传给单测子进程，避免并行测试争用同一份布局。
fn isolated(name: &str, run: fn(&Path) -> Test) -> Test {
    const ENV: &str = "SSMT4_TEST_GAME_IMPORT_HOME";
    if let Some(home) = env::var_os(ENV) {
        // 先签发临时 HOME 的活动根，再创建测试资产或打开任务缓存。
        drop(crate::server::filesystem::locations::writer_session()?);
        return run(Path::new(&home));
    }
    let home = tempfile::tempdir()?;
    // 继承开发环境时切回临时 HOME；否则会按仓库位置寻找活动根。
    let output = Command::new(env::current_exe()?)
        .args(["--exact", &format!("server::game_install::imports::tests::{name}")])
        .env_remove("SSMT4_DESKTOP_PORT")
        .env("HOME", home.path())
        .env(ENV, home.path())
        .output()?;
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Ok(())
}

struct Fixture {
    db: Connection,
    cache: PathBuf,
    data: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let db = Connection::open_in_memory()?;
        // 运行首发基线与正式增量，覆盖存量数据库的结构而非手写测试表。
        db.execute_batch(include_str!("../../../databases/baselines/V1__launcher.sql"))?;
        db.execute_batch(include_str!("../../../databases/migrations/V2__game_directory_imports.sql"))?;
        db.execute_batch(include_str!("../../../databases/migrations/V3__game_directory_updates.sql"))?;
        Ok(Self { db, cache: task_cache::root()?, data: UserDirs::current()?.data_dir() })
    }

    fn bind(&mut self, root: &Path, entry: &str, associated: Option<i64>) -> io::Result<()> {
        // 这里传入的都是显式路径；按资源自动选择的情况由宿主集成用例覆盖。
        let spec = Spec {
            game: GAME,
            folder: FOLDER,
            root,
            channel: "official",
            entry,
            explicit_entry: !entry.is_empty(),
            launcher: None,
            associated,
        };
        bind(&mut self.db, &self.cache, spec)
    }

    fn binding(&self) -> io::Result<Binding> {
        // 总是重新查询，防止用提交前保留的对象掩盖 SQLite 回滚错误。
        lookup(&self.db, GAME)?.ok_or_else(|| invalid("测试缺少导入登记"))
    }
}

fn external_game(home: &Path) -> io::Result<PathBuf> {
    let root = home.join("外部磁盘/游戏 A");
    // 入口在多级子树中，父目录不能代替原安装根。
    fs::create_dir_all(root.join("Client/Bin"))?;
    write_fixture(&root.join(ENTRY), b"payload")?;
    write_fixture(&root.join("save.dat"), b"save")?;
    Ok(root)
}

fn write_fixture(path: &Path, contents: &[u8]) -> io::Result<()> {
    let result = fs::write(path, contents);
    result.map_err(|error| io::Error::new(error.kind(), format!("写入测试文件 {}：{error}", path.display())))
}

fn assert_file_contents(path: &Path, wanted: &[u8]) -> io::Result<()> {
    let found = fs::read(path)?;
    assert_eq!(found, wanted, "{}", path.display());
    Ok(())
}

fn assert_issue(result: io::Result<impl std::fmt::Debug>, code: &str) {
    let error = result.expect_err("不应授予操作权限");
    assert_eq!(crate::UiIssue::from_io(&error).map(|issue| issue.code), Some(code), "{error}");
}

// 临时目录始终仍在同一卷上，模拟路径失联而不改变目录身份。
fn move_fixture(from: &Path, to: &Path) -> io::Result<()> {
    let result = fs::rename(from, to);
    result.map_err(|error| io::Error::new(error.kind(), format!("移动测试目录 {} → {}：{error}", from.display(), to.display())))
}

// 子树有可读的真实入口，必须由重叠检查而非入口校验挡住。
fn assert_overlap_refused(fixture: &mut Fixture, root: &Path) {
    let overlapping = root.join("Client");
    let spec = Spec {
        game: "another",
        folder: FOLDER,
        root: &overlapping,
        channel: "official",
        entry: "Bin/Game.exe",
        explicit_entry: true,
        launcher: None,
        associated: None,
    };
    assert!(bind(&mut fixture.db, &fixture.cache, spec).is_err());
}

#[test]
fn same_root_entry_correction_preserves_task_and_workspace() -> Test {
    isolated("same_root_entry_correction_preserves_task_and_workspace", |home| {
        let root = external_game(home)?;
        let mut f = Fixture::new()?;
        f.bind(&root, ENTRY, None)?;
        let before = f.binding()?.status(RuntimeMode::Proton)?;
        // 桌面可能从不同入口打开同一个目录；规范路径别名应沿用原任务。
        let alias = home.join("别名");
        symlink(&root, &alias)?;
        f.bind(&alias, ENTRY, None)?;
        let target = f.binding()?.launch_target(RuntimeMode::Proton)?;
        assert_eq!(target["taskId"], before.job_id);
        assert_eq!(target["gameDir"], json!(before.game_dir));
        assert_eq!(fs::read_link(&before.game_dir)?, root);
        assert_eq!(registry::database_floor(&f.db)?.to_string(), before.job_id);
        // 另一游戏不能认领已绑定根下的子树；根检查使用路径分量而非字符串前缀。
        assert_overlap_refused(&mut f, &root);
        // 在仍能读取旧入口时纠正误选；不存在的新入口不得覆盖登记。
        assert_issue(f.bind(&root, "Replacement.exe", None), "GAME_IMPORT_MISSING_ENTRY");
        assert_eq!(f.binding()?.launch_target(RuntimeMode::Proton)?["entry"], ENTRY);
        // 验证既有用户 Prefix 内容没有被新建工作区覆盖。
        let prefix_data = before.prefix.join("user.reg");
        write_fixture(&prefix_data, b"saved prefix")?;
        let replacement = root.join("Replacement.exe");
        write_fixture(&replacement, b"replacement")?;
        f.bind(&root, "Replacement.exe", None)?;
        assert_eq!(f.binding()?.launch_target(RuntimeMode::Proton)?["taskId"], before.job_id);
        assert_eq!(f.binding()?.launch_target(RuntimeMode::Proton)?["entry"], "Replacement.exe");
        assert_file_contents(&prefix_data, b"saved prefix")?;
        // 更正后入口被移动时，同一目录也可以重新选回原程序。
        fs::remove_file(replacement)?;
        assert_eq!(f.binding()?.status(RuntimeMode::Proton)?.state, ImportState::MissingEntry);
        f.bind(&root, ENTRY, None)?;
        assert_eq!(f.binding()?.launch_target(RuntimeMode::Proton)?["taskId"], before.job_id);
        Ok(())
    })
}

#[test]
fn unsafe_entry_never_grants_correction_or_update_authority() -> Test {
    isolated("unsafe_entry_never_grants_correction_or_update_authority", |home| {
        let root = external_game(home)?;
        let mut f = Fixture::new()?;
        f.bind(&root, ENTRY, None)?;
        let binding = f.binding()?;
        let entry = root.join(ENTRY);
        move_fixture(&entry, &root.join("Valid.exe"))?;
        // 冻结目标可以补写已证实不存在的文件，但不能把不安全的现有条目当空位。
        assert_eq!(binding.status(RuntimeMode::Proton)?.state, ImportState::MissingEntry);
        binding.update_root()?;
        symlink(root.join("Valid.exe"), &entry)?;
        assert_eq!(binding.status(RuntimeMode::Proton)?.state, ImportState::Unknown);
        let unknown = "GAME_IMPORT_STATUS_UNKNOWN";
        assert_issue(binding.launch_target(RuntimeMode::Proton), unknown);
        assert_issue(binding.update_root(), unknown);
        assert_issue(f.bind(&root, "Valid.exe", None), unknown);
        assert_eq!(f.binding()?, binding);
        fs::remove_file(&entry)?;
        fs::create_dir(&entry)?;
        assert_eq!(binding.status(RuntimeMode::Proton)?.state, ImportState::Unknown);
        Ok(())
    })
}

#[test]
// 磁盘和工作区分别换成可读目录，不能仅因为同路径存在就启动或解除。
fn replaced_paths_never_gain_launch_or_cleanup_authority() -> Test {
    isolated("replaced_paths_never_gain_launch_or_cleanup_authority", |home| {
        let root = external_game(home)?;
        let mut f = Fixture::new()?;
        f.bind(&root, ENTRY, None)?;
        let binding = f.binding()?;
        let status = binding.status(RuntimeMode::Proton)?;
        let offline = home.join("离线");
        move_fixture(&root, &offline)?;
        assert_eq!(binding.status(RuntimeMode::Proton)?.state, ImportState::Offline);
        // 用户的 Mod 工作区独立于启动权限，不要求外部盘在线。
        binding.workspace()?;
        let replacement = external_game(home)?;
        // 替代目录有同样的文件名和内容，但不是已登记的游戏根。
        assert_eq!(binding.status(RuntimeMode::Proton)?.state, ImportState::Changed);
        assert_issue(binding.launch_target(RuntimeMode::Proton), "GAME_IMPORT_CHANGED");
        assert!(f.bind(&replacement, ENTRY, None).is_err());
        let kept_prefix = status.prefix.with_extension("kept");
        move_fixture(&status.prefix, &kept_prefix)?;
        symlink(&offline, &status.prefix)?;
        move_fixture(&replacement, &home.join("代换目录"))?;
        move_fixture(&offline, &root)?;
        // 原盘回来也不能绕过代换的 Prefix；解除只允许操作映射，不触碰 Prefix。
        assert!(binding.launch_target(RuntimeMode::Proton).is_err());
        let removed = fs::remove_file(&status.game_dir);
        removed?;
        symlink(&offline, &status.game_dir)?;
        assert!(forget(&mut f.db, GAME, binding.job_id).is_err());
        assert_eq!(fs::read_link(&status.game_dir)?, offline);
        // 恢复匹配的映射后，可在外部盘再次离线时正常解除。
        let removed = fs::remove_file(&status.game_dir);
        removed?;
        symlink(&root, &status.game_dir)?;
        move_fixture(&root, &offline)?;
        forget(&mut f.db, GAME, binding.job_id)?;
        assert!(fs::symlink_metadata(&status.game_dir).is_err());
        assert!(kept_prefix.is_dir());
        assert_eq!(fs::read_link(&status.prefix)?, offline);
        assert_file_contents(&offline.join("save.dat"), b"save")?;
        assert!(lookup(&f.db, GAME)?.is_none());
        Ok(())
    })
}

const JOB: i64 = 123;

// 受管关联使用原安装登记与真实发布收据，不把外部入口伪造为 C: 安装。
fn managed_launcher(f: &Fixture) -> Test {
    let sql = "INSERT INTO game_installations (game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
        VALUES (?1,?2,?3,'official','default','1','C:/Publisher/Launcher.exe',lower(hex(zeroblob(32))))";
    let _registered = f.db.execute(sql, params![GAME, JOB, FOLDER])?;
    let task = f.data.join("Game").join(JOB.to_string());
    let prefix = task.join("Prefix");
    fs::create_dir_all(task.join(FOLDER))?;
    fs::create_dir_all(prefix.join("drive_c/Publisher"))?;
    fs::create_dir_all(prefix.join("dosdevices"))?;
    write_fixture(&prefix.join("drive_c/Publisher/Launcher.exe"), b"official")?;
    let row = registry::lookup(&f.db, GAME)?.expect("fixture managed launcher");
    let task_dir = File::open(&task)?;
    task_cache::save(&task_dir, layout::RECEIPT.as_ref(), &row)?;
    Ok(())
}

fn launcher_fixture(home: &Path) -> Result<(Fixture, PathBuf), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    managed_launcher(&fixture)?;
    Ok((fixture, external_game(home)?))
}

#[test]
fn associates_only_verified_c_launcher_and_reads_real_longest_drive() -> Test {
    isolated("associates_only_verified_c_launcher_and_reads_real_longest_drive", |home| {
        let (mut f, root) = launcher_fixture(home)?;
        // C: 本体入口未知时仍能关联，只有真实映射可提供盘符。
        assert!(f.bind(&root, "", Some(JOB + 1)).is_err());
        f.bind(&root, "", Some(JOB))?;
        let binding = f.binding()?;
        let status = binding.status(RuntimeMode::Proton)?;
        assert_eq!((status.state, status.windows_path), (ImportState::Ready, None));
        assert!(binding.launch_target(RuntimeMode::Proton).is_err());
        // 两个盘符覆盖同一路径时，具体盘符比 Z: 下的绝对路径更适合交给用户。
        let dos = status.prefix.join("dosdevices");
        symlink("/", dos.join("z:"))?;
        symlink(root.parent().expect("fixture external parent"), dos.join("d:"))?;
        assert_eq!(binding.status(RuntimeMode::Proton)?.windows_path.as_deref(), Some("D:\\游戏 A"));
        forget(&mut f.db, GAME, JOB)?;
        // 解除关联不会删除启动器，也不会把正式游戏目录替换成链接。
        assert_file_contents(&status.prefix.join("drive_c/Publisher/Launcher.exe"), b"official")?;
        assert!(!fs::symlink_metadata(&status.game_dir)?.is_symlink());
        assert_file_contents(&root.join("save.dat"), b"save")?;
        Ok(())
    })
}

#[test]
fn publisher_body_requires_live_same_task_association() -> Test {
    isolated("publisher_body_requires_live_same_task_association", |home| {
        let (mut f, root) = launcher_fixture(home)?;
        let body = |f: &Fixture| f.binding()?.publisher_body(JOB);
        f.bind(&root, "", Some(JOB))?;
        assert!(body(&f).is_err());

        f.bind(&root, ENTRY, Some(JOB))?;
        let entry = root.join(ENTRY);
        assert_eq!(body(&f)?, entry);
        assert!(f.binding()?.publisher_body(JOB + 1).is_err());
        assert!(f.bind(&root, "missing.exe", Some(JOB)).is_err());
        assert_eq!(body(&f)?, entry);

        let moved = root.with_file_name("离线正文");
        move_fixture(&root, &moved)?;
        assert_issue(body(&f), "GAME_IMPORT_OFFLINE");
        // 即使新盘同路径下有可读的同名入口，也不能替代原绑定。
        let replacement = external_game(home)?;
        assert_issue(body(&f), "GAME_IMPORT_CHANGED");
        fs::remove_dir_all(replacement)?;
        move_fixture(&moved, &root)?;
        fs::remove_file(&entry)?;
        assert_issue(body(&f), "GAME_IMPORT_MISSING_ENTRY");
        write_fixture(&entry, b"payload")?;
        f.db.execute("DELETE FROM game_installations WHERE game_id=?1", [GAME])?;
        assert!(body(&f).is_err());
        Ok(())
    })
}

#[test]
fn managed_c_relative_body_never_reads_old_workspace_after_relocation() -> Test {
    isolated("managed_c_relative_body_never_reads_old_workspace_after_relocation", |home| {
        let mut f = Fixture::new()?;
        managed_launcher(&f)?;
        let drive = windows::drive_path(&f.data, JOB);
        let body = drive.join("Game Content");
        let created = fs::create_dir(&body);
        created?;
        assert!(f.bind(&drive, "", Some(JOB)).is_err());
        assert!(f.bind(&drive.join("Publisher"), "", Some(JOB)).is_err());
        f.bind(&body, "", Some(JOB))?;
        let binding = f.binding()?;
        // Wine 通常用相对链接表示 C:；核对它按 dosdevices 的位置解析。
        symlink("../drive_c", drive.with_file_name("dosdevices").join("c:"))?;
        let ready = binding.status(RuntimeMode::Proton)?;
        assert_eq!((ready.state, ready.windows_path.as_deref()), (ImportState::Ready, Some("C:\\Game Content")));
        // 活动布局换到别处后，即使备份中仍有原件，也必须按新 Prefix 定位。
        let moved = home.join("迁移后");
        let expected = windows::drive_path(&moved, JOB).join("Game Content");
        fs::create_dir_all(&expected)?;
        // 即使原卷仍在，同路径形状的副本没有原目录的身份。
        assert_eq!(binding.root_at(&moved).as_ref(), expected.as_path());
        assert_eq!(binding.inspect(&moved, &expected, Some(RuntimeMode::Proton)), (ImportState::Changed, None));
        assert!(body.is_dir());
        Ok(())
    })
}
