//! 启动实际发布入口，使用独立用户目录；并发用例中的每一个子进程都有自己的 SQLite 连接。

mod database_cli;
mod database_startup;
mod migration_fixture;
#[cfg(ssmt4_database_dev)]
mod onboarding;
use migration_fixture::{assert_launcher_baseline, seed_legacy};
use rusqlite::{Connection, TransactionBehavior};
use std::{
    error::Error,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn Error>>;

struct App {
    dir: TempDir,
    root: PathBuf,
}

impl App {
    fn new() -> io::Result<Self> {
        // 独立目录也用于保存 Config，测试不能接触运行者的 HOME。
        let dir = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir()?;
        let root = dir.path().join(".SSMT4-Linux/config");
        fs::create_dir_all(&root)?;
        Ok(Self { dir, root })
    }

    fn database(&self) -> PathBuf {
        self.root.join("ssmt4.sqlite3")
    }

    fn bind_roots(&self) -> TestResult {
        let output = self.command().args(["ui-preferences", "github-token"]).output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(output.stdout, b"false");
        Ok(())
    }

    /// 工作目录没有源码和迁移资源，进程只能使用构建时嵌入的迁移。
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"));
        command
            .current_dir(self.dir.path())
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env_remove("SSMT4_DESKTOP_PORT")
            .env_remove(ssmt4_linux::RESOURCE_ENV)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
}

fn assert_started(output: Output) {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"Hello, world!\n");
}

/// 标准输出出现问候即说明启动逻辑已经运行，退出码和标准错误则反映 Core 的失败链。
fn assert_initialization_failed(output: Output, details: &[&str]) {
    let message = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{message}");
    assert!(output.stdout.is_empty());
    assert!(
        message.lines().any(|line| details.iter().all(|&detail| line.contains(detail))
            && (line.contains(" ERROR [core.lifecycle] Core 启动或关闭失败：") && line.contains("Initialization")
                || line.contains(" ERROR [core.launcher] 应用启动或运行失败："))),
        "{message}"
    );
}

/// 直接写入非法字节才能检验真实启动入口，预置失败时指出用例路径。
fn seed(path: &Path, data: &[u8]) -> io::Result<()> {
    let written = fs::write(path, data);
    written.map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

/// 在只分发二进制的情况下，再次启动仍保留基线记录的时间和校验和。
#[test]
fn packaged_startup_uses_embedded_sql_and_preserves_history() -> TestResult {
    let (app, db) = fresh_database()?;
    let first = migration_stamp(&db)?;
    assert_launcher_baseline(&db)?;
    // 正式启动嵌入提交凭据表，但建库本身不能生成恢复证明。
    let sql = "SELECT (SELECT token FROM metadata_recovery_commit WHERE singleton=1)";
    let commit: Option<String> = db.query_row(sql, [], |row| row.get(0))?;
    assert!(commit.is_none());
    // 活动任务不能被误写为历史；未完成状态必须被数据库自身的约束拒绝。
    let invalid = db.execute(
        "INSERT INTO install_history(job_id,kind,release_id,display_name,phase)
        VALUES (1,'dxvk','test','Test','downloading')",
        [],
    );
    assert_constraint(invalid);
    assert_started(app.command().output()?);
    assert_launcher_baseline(&db)?;
    assert_eq!(migration_stamp(&db)?, first);
    Ok(())
}

// 时间和校验和是单独比较的提交凭据，不用重新执行脚本推导它们。
fn migration_stamp(db: &Connection) -> rusqlite::Result<(String, String)> {
    db.query_row("SELECT applied_on,checksum FROM refinery_schema_history WHERE name='launcher'", [], |row| row.try_into())
}

fn assert_constraint(result: rusqlite::Result<usize>) {
    assert_eq!(result.unwrap_err().sqlite_error_code(), Some(rusqlite::ErrorCode::ConstraintViolation));
}

#[test]
fn fresh_database_records_component_and_game_history() -> TestResult {
    let (_app, db) = fresh_database()?;
    // 首行保留失败详情；次行验证终态可见触发器也接收游戏类别。
    db.execute_batch(
        "INSERT INTO install_history VALUES(48,'dxvk','version','failed','组件',123,'写入失败');
         INSERT INTO install_history VALUES(49,'game','sample','complete','游戏',0,NULL);",
    )?;
    let matching = "SELECT count(*) FROM install_history WHERE
        (job_id,kind,release_id,phase,display_name,total_bytes,error)=(48,'dxvk','version','failed','组件',123,'写入失败')";
    assert_eq!(db.query_row(matching, [], |row| row.get::<_, u32>(0))?, 1);
    assert_eq!(visible_job_ids(&db)?, "48,49");
    Ok(())
}

/// 新类别的结算不能重新显示已隐藏的历史或丢掉组件重试及阶段记录。
#[test]
fn migoto_history_preserves_existing_visibility_and_retries() -> TestResult {
    let (_app, db) = fresh_database()?;
    db.execute_batch(
        "INSERT INTO install_history VALUES(41,'proton','version','failed','初次任务',8,'断流');
         INSERT INTO install_history VALUES(42,'proton','version','complete','重试任务',8,NULL);
         INSERT INTO component_job_retries VALUES(41,42);
         DELETE FROM visible_install_history WHERE job_id=41;
         INSERT INTO install_history VALUES(43,'migoto','xxmi-libs:v1','complete','XXMI v1',12,NULL);",
    )?;
    assert_terminal_history(&db, (41, 43), ("42,43", 12))?;
    let retry: i64 = db.query_row("SELECT retry_job FROM component_job_retries WHERE failed_job=41", [], |row| row.get(0))?;
    assert_eq!(retry, 42);
    // 使用未占用的失败号，分别验证排序约束和缺失的外键。
    let insert = "INSERT INTO component_job_retries VALUES (?1,?2)";
    for jobs in [[43, 41], [42, 99]] {
        let invalid = db.execute(insert, jobs);
        assert_constraint(invalid);
    }
    Ok(())
}

#[test]
fn remote_mod_history_keeps_hidden_receipts_readable() -> TestResult {
    let (_app, db) = fresh_database()?;
    db.execute_batch(
        "INSERT INTO install_history VALUES(61,'migoto','xxmi:v1','complete','XXMI',12,NULL);
         INSERT INTO install_history VALUES(62,'migoto','xxmi:v2','failed','XXMI',12,'断流');
         DELETE FROM visible_install_history WHERE job_id=61;
         INSERT INTO install_history VALUES(63,'remote_mod','game:52:nexus:4:3','complete','实际名称',34,NULL);",
    )?;
    assert_terminal_history(&db, (61, 63), ("62,63", 34))?;
    // 旧回执即使不再可见，也必须仍能供按编号的查询读取。
    let retained: String = db.query_row("SELECT release_id FROM install_history WHERE job_id=61", [], |row| row.get(0))?;
    assert_eq!(retained, "xxmi:v1");
    Ok(())
}

// 新终态须生成真实字节样本；此前的终态只能留下一份阶段记录。
fn assert_terminal_history(db: &Connection, (old, completed): (i64, i64), (visible, bytes): (&str, i64)) -> TestResult {
    let stages: (i64, i64) = db.query_row(
        "SELECT (SELECT count(*) FROM task_stages WHERE job_id=?1),
                (SELECT received FROM task_stages WHERE job_id=?2 AND phase='complete')",
        [old, completed],
        |row| row.try_into(),
    )?;
    assert_eq!(stages, (1, bytes));
    assert_eq!(visible_job_ids(db)?, visible);
    Ok(())
}

fn visible_job_ids(db: &Connection) -> rusqlite::Result<String> {
    // 固定父号顺序，断言不依赖 SQLite 当前选择的扫描方向。
    let sql = "SELECT group_concat(job_id,',') FROM (SELECT job_id FROM visible_install_history ORDER BY job_id)";
    let ids = db.query_row(sql, [], |row| row.get(0))?;
    Ok(ids)
}

// 真实应用负责建库；外键开关是每连接独立的，测试连接也必须显式启用。
fn fresh_database() -> Result<(App, Connection), Box<dyn Error>> {
    let app = App::new()?;
    assert_started(app.command().output()?);
    let db = Connection::open(app.database())?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok((app, db))
}

#[test]
fn fresh_database_records_maintenance_receipts() -> TestResult {
    let (_app, db) = fresh_database()?;
    // 维护回执以运行编号独立保存，无须伪造安装任务。
    db.execute_batch("INSERT INTO game_maintenance_runs VALUES(7,'sample',42,'original','{}',100)")?;
    let receipt: (String, i64, String, String, i64) =
        db.query_row("SELECT game,job_id,revision,report,updated_ms FROM game_maintenance_runs WHERE run_id=7", [], |row| row.try_into())?;
    let (game, job, revision, report, timestamp) = receipt;
    assert_eq!((game.as_str(), job, revision.as_str(), report.as_str(), timestamp), ("sample", 42, "original", "{}", 100));
    Ok(())
}

// 旧桌面的只读请求即使参数合法也不能接管启动流程或触发数据迁移。
#[test]
fn retired_desktop_helper_cannot_initialize_user_storage() -> TestResult {
    let app = App::new()?;
    let output = app.command().args(["ui-diagnostics", "scan"]).output()?;
    assert!(!output.status.success());
    assert!(!app.database().try_exists()?);
    assert!(!app.dir.path().join(".SSMT4-Linux/locations").try_exists()?);
    assert!(!app.dir.path().join(".ssmt4-linux-locations").try_exists()?);
    Ok(())
}

#[test]
fn startup_does_not_relabel_a_previous_launcher_database_as_v1() -> TestResult {
    let (app, db) = fresh_database()?;
    // 预发布库即使有相同的业务表和 launcher 名称，也不能被降级成首发 V1。
    db.execute_batch(
        "BEGIN;
         INSERT INTO proton_imports VALUES('/external/old-tool');
         UPDATE refinery_schema_history SET version=22 WHERE name='launcher';
         PRAGMA user_version=22;
         COMMIT;",
    )?;
    drop(db);
    assert_rejected_without_write(&app, &["数据库版本较新"])?;
    Ok(())
}

/// 退役系列及无法核实的历史保留原件；显式移开后才创建新库。
#[test]
fn rejects_retired_or_unverified_history_without_write() -> TestResult {
    for (names, details) in [
        (&["baseline"][..], ["旧版数据库需要手动重建", "备份并移开原 ssmt4.sqlite3"]),
        (&["library"][..], ["迁移历史不匹配", "校验和"]),
        (&["launcher"][..], ["迁移历史不匹配", "校验和"]),
    ] {
        let app = App::new()?;
        app.bind_roots()?;
        let path = app.database();
        seed_legacy(&path, names)?;
        let original = assert_rejected_without_write(&app, &details)?;
        let backup = app.root.join("user-backup.sqlite3");
        // 在同一配置卷只移走目录项，不改原库。
        let moved = fs::rename(&path, &backup);
        moved?;
        assert_started(app.command().output()?);
        let db = Connection::open(path)?;
        assert_launcher_baseline(&db)?;
        // 手动重建不能把备份库里的登记误认为新库数据。
        let imports: i64 = db.query_row("SELECT count(*) FROM proton_imports", [], |r| r.get(0))?;
        assert_eq!(imports, 0);
        let archived = fs::read(backup)?;
        assert_eq!(archived, original);
    }
    Ok(())
}

// 逐字节核对拒绝前后的原件，不再打开连接干扰它。
fn assert_rejected_without_write(app: &App, reasons: &[&str]) -> Result<Vec<u8>, Box<dyn Error>> {
    let before = fs::read(app.database())?;
    assert_initialization_failed(app.command().output()?, reasons);
    let after = fs::read(app.database())?;
    assert_eq!(after, before);
    Ok(before)
}

/// Config 失败时数据库路径还不存在；数据库内容损坏时也不能进入问候输出步骤。
#[test]
fn startup_stops_at_the_first_failing_service() -> TestResult {
    let app = App::new()?;
    app.bind_roots()?;
    let config = app.root.join("global.conf");
    seed(&config, b"version=9\n")?;
    assert_initialization_failed(app.command().output()?, &["global.conf"]);
    assert!(!app.database().try_exists()?);
    fs::remove_file(config)?;
    // 配置可正常加载后再制造数据库错误，以区分两个启动阶段。
    seed(&app.database(), b"cannot be opened as SQLite")?;
    assert_rejected_without_write(&app, &["ssmt4.sqlite3"]).map(drop)
}

/// 外部 SQLite 文件有真实用户数据却没有迁移记录时，启动失败并回滚历史表的创建。
#[test]
fn existing_unversioned_schema_is_left_intact() -> TestResult {
    let app = App::new()?;
    app.bind_roots()?;
    let db = Connection::open(app.database())?;
    db.execute_batch(include_str!("../server/database/migration/tests/fixtures/V1__sample.sql"))?;
    db.execute_batch("INSERT INTO sample(value) VALUES ('original')")?;
    assert_initialization_failed(app.command().output()?, &["没有迁移历史"]);
    assert_eq!(db.query_row("SELECT value FROM sample", [], |row| row.get::<_, String>(0))?, "original");
    let history = db.prepare("SELECT version FROM refinery_schema_history");
    assert!(history.is_err());
    Ok(())
}

/// 用 Linux 的打开文件列表确认每个子进程已到达数据库，而不是依靠固定延时猜测。
fn opened(pid: u32, target: &Path) -> io::Result<bool> {
    for fd in fs::read_dir(format!("/proc/{pid}/fd"))? {
        // 子进程可能在枚举之后关闭这个描述符，此时继续检查其余链接。
        match fd?.path().read_link() {
            Ok(path) if path == target => return Ok(true),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(false)
}

fn wait_for_contention(workers: &[Child], target: &Path) -> io::Result<()> {
    // 使用同一个截止时间，且短于写锁超时，以便每个已到达的进程都能参与竞争。
    let deadline = Instant::now() + Duration::from_secs(3);
    workers.iter().try_for_each(|worker| wait_for_database(worker.id(), target, deadline))
}

/// 父进程持有写锁期间，打开目标文件的子进程会留在该数据库上等待。
fn wait_for_database(pid: u32, target: &Path, deadline: Instant) -> io::Result<()> {
    while !opened(pid, target)? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("子进程 {pid} 未到达数据库 {}", target.display())));
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// 直接迁移绕过 Core 的首启锁，使多个进程实际竞争同一个 SQLite 写锁。
#[test]
fn concurrent_processes_apply_one_migration_history() -> TestResult {
    let app = App::new()?;
    app.bind_roots()?;
    let path = app.database();
    let mut db = Connection::open(&path)?;
    let holder = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let workers = (0..6).map(|_| app.command().args(["db", "migrate"]).spawn()).collect::<io::Result<Vec<_>>>()?;
    let contended = wait_for_contention(&workers, &path);
    drop(holder);
    // 释放父锁后等待真实进程退出，检查全部启动结果以及最终持久化的行数。
    for worker in workers {
        let result = worker.wait_with_output()?;
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert!(result.stdout.ends_with(b"migrate: ok\n"));
    }
    contended?;
    assert_launcher_baseline(&db)?;
    Ok(())
}
