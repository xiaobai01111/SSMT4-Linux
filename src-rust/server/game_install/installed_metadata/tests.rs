//! 真实的 SQLite 与两级目录都在临时数据根内，测试不读取用户配置或游戏。

use super::{Job, Prepared, Sources, at, task_cache};
use crate::server::{database::Database, download::object_identity, game_install::verification};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
};

// 用恰好相邻的两个大小覆盖独立分流，避免测试只检查一个很小的示例。
const BOUNDARY: usize = 10 * 1024 * 1024;
type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

struct Fixture {
    scratch: tempfile::TempDir,
    db: Database,
    task: File,
    root: File,
}

impl Fixture {
    fn new() -> Result<Self> {
        let scratch = tempfile::tempdir().map_err(|e| at("创建安装元数据夹具", e))?;
        // 夹具走完整数据库迁移，但不经当前用户位置解析。
        let path = scratch.path();
        let open = |name: &str| -> io::Result<File> {
            let child = path.join(name);
            let created = fs::create_dir(&child);
            created.map_err(|e| at(name, e))?;
            let opened = File::open(child);
            opened.map_err(|e| at(name, e))
        };
        let task = open("task")?;
        let root = open("installed")?;
        let db = Database::open_at(&path.join("catalog.sqlite3"))?;
        Ok(Self { scratch, db, task, root })
    }

    fn installed(&self) -> std::path::PathBuf {
        self.scratch.path().join("installed")
    }

    // 摘要针对原字节，而不是将夹具序列化后与自己比较。
    fn source(&self, name: &str, bytes: &[u8]) -> io::Result<(File, String)> {
        let path = self.scratch.path().join("task").join(name);
        let written = fs::write(&path, bytes);
        written.map_err(|e| at(name, e))?;
        let file = File::open(path).map_err(|e| at(name, e))?;
        Ok((file, verification::hex(Sha256::digest(bytes))))
    }
}

#[test]
fn keeps_exact_bytes_and_replays_an_already_renamed_cache() -> Result<()> {
    let f = Fixture::new()?;
    let db = f.db.read_connection()?;
    let plan = vec![41; BOUNDARY];
    // 同一任务一份内联、一份外置；任务号不能被当成整组大小的阈值。
    let index = vec![19; BOUNDARY + 1];
    let (p, plan_sha) = f.source("plan.json", &plan)?;
    let (i, index_sha) = f.source("index", &index)?;
    let sha = (plan_sha.as_str(), Some(index_sha.as_str()));
    let job = Job { db, id: 1, sha };
    let dirs = (&f.task, &f.root);
    let staged = Prepared::copy(dirs, Sources { plan: (&p, sha.0), integrity: Some((&i, &index_sha)) })?.save(job, &f.task)?;
    let held = replay_rename(&f, job, staged)?;
    // 同时核对分流、摘要和数据库中已经清除的发布意图。
    let sql = "SELECT plan_bytes,plan_path,integrity_bytes,integrity_path,stage_name
        FROM game_installed_metadata WHERE job_id=1 AND plan_sha256=?1 AND integrity_sha256=?2";
    type StoredMetadata = (Vec<u8>, Option<String>, Option<Vec<u8>>, Option<String>, Option<String>);
    let row: StoredMetadata = db.query_row(sql, rusqlite::params![sha.0, sha.1], |r| r.try_into())?;
    assert_eq!(row, (plan, None::<String>, None::<Vec<u8>>, Some("cache/integrity.jsonl".to_owned()), None::<String>));
    let path = f.installed().join("cache/integrity.jsonl");
    assert_eq!(fs::read(&path)?, index);
    // 正式相对路径随整棵安装树迁移，旧 cache inode 不是迁移后读取权限。
    let target = f.scratch.path().join("relocated");
    let created = fs::create_dir_all(target.join("cache"));
    created.map_err(|e| at("建立新卷夹具", e))?;
    let copied = fs::copy(path, target.join("cache/integrity.jsonl")).map_err(|e| at("复制新卷校验清单", e))?;
    assert_eq!(copied, index.len() as u64);
    let root = File::open(target).map_err(|e| at("重开新卷正式根", e))?;
    let cache = task_cache::local_child(&root, "cache".as_ref())?;
    assert_ne!(object_identity(&held)?, object_identity(&cache)?);
    let saved = job.find()?.expect("持久相对路径");
    saved.publish(job, (&f.task, &root))?;
    Ok(())
}

// 将冲突和断电模拟放在同一次发布意图中，检查失败确实保留原暂存身份。
fn replay_rename(f: &Fixture, job: Job<'_>, staged: super::storage::Stored) -> Result<File> {
    let name = staged.stage.expect("大件必须暂存到私有目录");
    let held = task_cache::local_child(&f.task, name.as_ref())?;
    assert_eq!(staged.cache, Some(object_identity(&held)?));
    // 模拟确认不存在之后玩家新建同名文件；改名失败不得覆盖或清除数据库意图。
    let occupied = f.installed().join("cache");
    let written = fs::write(&occupied, b"user cache file");
    written.map_err(|e| at("安装后出现的冲突文件", e))?;
    let dirs = (&f.task, &f.root);
    let pending = job.find()?.expect("存在原发布意图");
    assert!(pending.publish(job, dirs).is_err());
    let user_file = fs::read(&occupied)?;
    assert_eq!(user_file.as_slice(), b"user cache file");
    let removed = fs::remove_file(occupied);
    removed.map_err(|e| at("移除夹具冲突文件", e))?;
    // 模拟掉电恰在目录改名之后、数据库清除意图之前。
    let renamed = fs::rename(f.scratch.path().join("task").join(name), f.installed().join("cache"));
    renamed.map_err(|e| at("模拟断电前改名", e))?;
    let stored = job.find()?.expect("从库重放已提交的意图");
    stored.publish(job, dirs)?;
    Ok(held)
}

#[test]
fn cache_conflict_keeps_user_files_but_small_metadata_still_fits() -> Result<()> {
    let f = Fixture::new()?;
    let db = f.db.read_connection()?;
    // 旧安装的正版正文也可能恰好叫 cache；不能创建子文件或重命名它。
    let occupied = f.installed().join("cache");
    let created = fs::create_dir(&occupied);
    created.map_err(|e| at("建立旧版同名游戏正文", e))?;
    let written = fs::write(occupied.join("save"), b"user");
    written.map_err(|e| at("写入旧版存档哨兵", e))?;
    // 稀疏文件足以声明大件；应在读取其正文前判定位置冲突。
    let large = File::create(f.scratch.path().join("task/large")).map_err(|e| at("创建大件夹具", e))?;
    large.set_len(BOUNDARY as u64 + 1).map_err(|e| at("设置大件长度", e))?;
    let sha = "a".repeat(64);
    let dirs = (&f.task, &f.root);
    let result = Prepared::copy(dirs, Sources { plan: (&large, &sha), integrity: None });
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::AlreadyExists);
    // 阈值只约束单份元数据；内联不需要使用或改动被占用的位置。
    let (small, sha) = f.source("small", b" exact \n")?;
    let job = Job { db, id: 1, sha: (&sha, None) };
    let payload = Prepared::copy(dirs, Sources { plan: (&small, &sha), integrity: None })?;
    let stored = payload.save(job, &f.task)?;
    stored.publish(job, dirs)?;
    let content: Vec<u8> = db.query_row("SELECT plan_bytes FROM game_installed_metadata WHERE job_id=1", [], |r| r.get(0))?;
    assert_eq!(content.as_slice(), b" exact \n");
    let save = fs::read(occupied.join("save"))?;
    assert_eq!(save.as_slice(), b"user");
    Ok(())
}

#[test]
fn rejects_mismatching_source_without_committing_metadata() -> Result<()> {
    let f = Fixture::new()?;
    let db = f.db.read_connection()?;
    // 无匹配摘要不能注册；错误返回后仍能从原任务恢复。
    let (source, _) = f.source("plan.json", b"changed plan")?;
    let sha = "a".repeat(64);
    let result = Prepared::copy((&f.task, &f.root), Sources { plan: (&source, &sha), integrity: None });
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidData);
    let job = Job { db, id: 1, sha: (&sha, None) };
    assert!(job.find()?.is_none());
    Ok(())
}
