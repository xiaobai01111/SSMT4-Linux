//! 测试只操作独立目录和内存 SQLite，不解析用户布局。

mod isolation;

use super::*;
use crate::server::{config::DATABASE_FILE, download::object_identity, filesystem::Isolation};
use serde_json::{Value, json};
use std::fs::{self, FileTimes};

const JOB: i64 = 7;
type Test = Result<(), Box<dyn std::error::Error>>;

fn temp_directory() -> io::Result<(tempfile::TempDir, File)> {
    let temp = tempfile::tempdir()?;
    let dir = File::open(temp.path())?;
    Ok((temp, dir))
}

struct Fixture {
    root: tempfile::TempDir,
    dir: File,
    db: Connection,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let (root, dir) = temp_directory()?;
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../databases/baselines/V1__launcher.sql"))?;
        Ok(Self { root, dir, db })
    }

    // 旧格式与新格式共享同一份语义记录，但必须走不同的持久入口。
    fn write_legacy(&self, phase: &str) -> io::Result<Value> {
        let value = record(&self.dir, phase)?;
        task_cache::save(&self.dir, LEGACY.as_ref(), &value)?;
        Ok(value)
    }

    fn insert(&self, phase: &str) -> io::Result<Value> {
        let value = record(&self.dir, phase)?;
        save(&self.db, (JOB, &self.dir), &value)?;
        Ok(value)
    }

    fn restore(&self) -> io::Result<Option<Value>> {
        restore(&self.db, (JOB, &self.dir), |_| Ok(()))
    }

    fn has_pending_archive(&self) -> rusqlite::Result<bool> {
        let sql = "SELECT legacy_stage IS NOT NULL FROM download_tasks WHERE job_id=?1 AND kind='game'";
        self.db.query_row(sql, [JOB], crate::server::database::first_column)
    }
}

fn record(dir: &File, phase: &str) -> io::Result<Value> {
    Ok(json!({"id":JOB,"phase":phase,"directory":object_identity(dir)?,"settled":phase == "complete"}))
}

#[test]
fn legacy_import_is_durable_before_removal() -> Test {
    let f = Fixture::new()?;
    let value = f.write_legacy("complete")?;
    let old = f.root.path().join(LEGACY);
    let time = UNIX_EPOCH + Duration::new(123, 456_789);
    // 不使用整秒时间，确认导入后也保留旧介质的精确截止时刻。
    let file = File::open(&old)?;
    file.set_times(FileTimes::new().set_modified(time))?;
    // 只读查询不抢迁移写锁，也不会消耗老文件。
    assert_eq!(load_from::<Value>(&f.db, JOB, &f.dir)?, Some(value.clone()));
    assert_eq!(updated_at(&f.db, JOB, &f.dir)?, Some(time));
    assert!(old.is_file());
    // 触发器模拟 SQLite 写入失败：旧文件仍是下一次启动的凭据。
    f.db.execute_batch(
        "CREATE TRIGGER refuse_import BEFORE INSERT ON download_tasks WHEN NEW.kind='game'
        BEGIN SELECT raise(ABORT,'import failure'); END",
    )?;
    assert!(f.restore().is_err());
    assert!(old.is_file());
    f.db.execute_batch("DROP TRIGGER refuse_import")?;
    assert_eq!(f.restore()?, Some(value.clone()));
    assert!(stored(&f.db, JOB)?.is_some_and(|(_, mark)| mark.is_some()));
    assert_eq!(updated_at(&f.db, JOB, &f.dir)?, Some(time));
    assert!(!old.exists() && !f.has_pending_archive()?);
    // 同字节的新文件不能冒领已解绑的旧身份。
    task_cache::save(&f.dir, LEGACY.as_ref(), &value)?;
    assert_eq!(f.restore()?, Some(value));
    assert!(old.is_file());
    Ok(())
}

#[test]
fn archive_replays_the_moved_inode_without_touching_the_new_name() -> Test {
    let f = Fixture::new()?;
    let value = f.write_legacy("complete")?;
    let (source, text) = legacy(&f.dir)?.ok_or_else(invalid)?;
    let (stamp, time) = FileMark::measured(&source)?;
    let stage = Isolation::reserve(&f.dir)?;
    legacy_storage::register(&f.db, (JOB, &stage), (&text, &stamp, time))?;
    // 直接制造改名已完成、尚未移除隔离正文的断电窗口。
    stage.take(LEGACY.as_ref())?;
    stage.sync()?;
    task_cache::save(&f.dir, LEGACY.as_ref(), &value)?;
    // 回收只允许删除被移走的 inode；原名后来出现的同内容文件必须保留。
    let replacement = f.root.path().join(LEGACY);
    let token = stage.token().to_owned();
    let identity = stage.identity()?;
    drop(stage);
    assert_eq!(f.restore()?, Some(value));
    assert!(!f.has_pending_archive()?);
    assert!(Isolation::reopen(&f.dir, &token, identity)?.is_none());
    assert!(replacement.is_file());
    Ok(())
}

#[test]
fn sqlite_is_authoritative_but_other_files_are_preserved() -> Test {
    let f = Fixture::new()?;
    let stale = f.write_legacy("complete")?;
    let value = f.insert("queued")?;
    assert_eq!(f.restore()?, Some(value));
    // SQLite 已提交的活动状态不能被旧文件中的成功阶段取代。
    assert_eq!(task_cache::load::<Value>(&f.dir, LEGACY.as_ref())?, Some(stale));
    // 保留不匹配的老叶仅供诊断；数据库命中不能触发对它的删除。
    assert_replacement_cannot_bind(&f)?;
    assert!(load_from::<Value>(&f.db, JOB + 1, &f.dir).is_err());
    Ok(())
}

fn assert_replacement_cannot_bind(f: &Fixture) -> Test {
    let (_other, replacement) = temp_directory()?;
    // 目录即使有同编号和同格式 JSON，也不能取得原任务的写权限。
    assert!(load_from::<Value>(&f.db, JOB, &replacement).is_err());
    assert!(save(&f.db, (JOB, &replacement), &record(&replacement, "queued")?).is_err());
    Ok(())
}

#[test]
fn moved_terminal_cache_is_not_readopted() -> Test {
    let f = Fixture::new()?;
    let value = f.insert("complete")?;
    let (copied, copied_dir) = temp_directory()?;
    task_cache::save(&copied_dir, LEGACY.as_ref(), &value)?;
    // 允许移动已结任务，但重启不会向复制件重新授予权限或移除记录。
    // 原目录仍打开，避免复制件因复用已释放的 inode 误过身份检查。
    check_move(Some(&f.db), JOB, &copied_dir)?;
    assert_eq!(restore::<Value>(&f.db, (JOB, &copied_dir), |_| Ok(()))?, None);
    assert!(load_from::<Value>(&f.db, JOB, &copied_dir).is_err());
    assert!(copied.path().join(LEGACY).is_file());
    Ok(())
}

#[test]
fn hot_open_does_not_create_or_migrate_the_library() -> Test {
    let (temp, config) = temp_directory()?;
    let path = temp.path().join(DATABASE_FILE);
    assert!(open_in(&config)?.is_none());
    assert!(!path.exists());
    // 文件存在但从未建表时，热读也不能写入 SQLite 文件头。
    let empty = File::create(&path)?;
    assert!(open_in(&config)?.is_none());
    assert_eq!(empty.metadata()?.len(), 0);
    let db = Connection::open(&path)?;
    db.pragma_update(None, "user_version", 12)?;
    drop(db);
    let original = fs::read(&path)?;
    assert!(open_in(&config).is_err());
    assert!(fs::read(&path)? == original);
    Ok(())
}

#[test]
fn legacy_completion_requires_intact_shared_tables() -> Test {
    let (temp, dir) = temp_directory()?;
    let path = temp.path().join(DATABASE_FILE);
    // 老 JSON 只提供目录身份；与数据库中的成功回执匹配才可跳过恢复。
    let record = json!({"id":JOB,"game_id":"legacy","folder":"Legacy","phase":"complete",
        "directory":object_identity(&dir)?,"total":9});
    task_cache::save(&dir, LEGACY.as_ref(), &record)?;
    let writer = database::Database::open_at(&path)?;
    // 自动恢复必须在只读连接看到已提交的成功历史，不能由旧缓存补写回执。
    let conn = writer.read_connection()?;
    let sql = "INSERT INTO install_history(job_id,kind,release_id,display_name,phase,total_bytes)
        VALUES(?1,'game','legacy','Legacy','complete',9)";
    let inserted = conn.execute(sql, [JOB])?;
    assert_eq!(inserted, 1);

    let reader = open_in(&dir)?.ok_or_else(invalid)?;
    let reader = reader.read_connection()?;
    assert!(reader.is_readonly(rusqlite::MAIN_DB)?);
    assert!(members_retired(reader, JOB, &dir)?);

    // 已初始化的库缺表时，即使旧日志与成功历史都在，也不能跳过成员恢复。
    conn.execute_batch("DROP TABLE game_retirements")?;
    assert!(members_retired(reader, JOB, &dir).is_err());
    assert!(temp.path().join(LEGACY).is_file());
    Ok(())
}
