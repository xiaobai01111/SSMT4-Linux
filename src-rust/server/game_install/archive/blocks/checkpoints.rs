//! SQLite 只接收已经同步的文件与目录；检查点不能跨计划或跨候选树复用。
use super::{ChunkFile, Stamp, WrittenFiles, invalid};
use crate::server::{
    database::{self, Database},
    download::object_identity,
    filesystem::storage_volume,
    game_install::transfer::parent_of,
};
use rusqlite::params;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
    path::Path,
    time::{Duration, Instant},
};

pub(in crate::server::game_install) struct Checkpoints<'root, 'files> {
    db: Database,
    job: i64,
    root: &'root File,
    last: Instant,
    pending: Vec<(&'files str, (Stamp, [u8; 32]))>,
}

impl<'root, 'files> Checkpoints<'root, 'files> {
    pub fn bind(scope: (i64, &str), root: &'root File) -> io::Result<Self> {
        Self::with_database(database::for_user()?, scope, root)
    }

    // 事务把计划摘要和目录身份绑定到父任务号，不能只依赖可重命名的路径。
    fn with_database(mut db: Database, scope: (i64, &str), root: &'root File) -> io::Result<Self> {
        let (job, sha) = scope;
        let identity = object_identity(root)?;
        db.write_transaction(|tx| {
            let register = "INSERT INTO sophon_candidates VALUES(?1,?2,?3) ON CONFLICT(job_id) DO NOTHING";
            let inserted = tx.execute(register, params![job, sha, identity])?;
            if inserted != 0 {
                return Ok(());
            }
            // 即使任务号相同，原候选或冻结计划被替换也必须拒绝重放。
            let expected = tx.query_row(
                "SELECT directory FROM sophon_candidates WHERE job_id=?1 AND plan_sha=?2",
                params![job, sha],
                database::first_column::<[u8; 16]>,
            )?;
            if expected != identity && !storage_volume::matches_packed(root, expected)? {
                return Err(invalid("检查点与原候选目录不符").into());
            }
            Ok(())
        })
        .map_err(io::Error::other)?;
        Ok(Self { db, job, root, last: Instant::now(), pending: Vec::new() })
    }

    // 路径引用被冻结清单持有；数据库中的陌生路径不能用于打开文件。
    pub fn load(&self, files: &'files [ChunkFile]) -> io::Result<WrittenFiles<'files>> {
        let names: HashMap<_, _> = files.iter().map(|f| (f.path.as_str(), f)).collect();
        // 只在读取事务内采集当前父任务的行，后台工人尚未分配输出文件。
        let conn = self.db.read_connection().map_err(io::Error::other)?;
        let mut stmt = conn.prepare("SELECT path,stamp,digest FROM sophon_files WHERE job_id=?1").map_err(io::Error::other)?;
        let rows = stmt.query_map([self.job], |row| row.try_into()).map_err(io::Error::other)?;
        let mut saved = WrittenFiles::new();
        for row in rows {
            let (path, raw, digest): (String, String, [u8; 32]) = row.map_err(io::Error::other)?;
            let matching = names.get(path.as_str());
            let file = matching.ok_or_else(|| invalid("检查点文件不属于冻结计划"))?;
            let proof = self.validate(file, (&raw, digest))?;
            saved.insert(file.path.as_str(), proof);
        }
        Ok(saved)
    }

    // 只重用冻结计划规定的长度与已同步的同一 inode；等长改写也会改变 ctime。
    fn validate(&self, file: &ChunkFile, (raw, digest): (&str, [u8; 32])) -> io::Result<(Stamp, [u8; 32])> {
        let stamp: Stamp = serde_json::from_str(raw)?;
        // 已冻结名通过普通文件约束打开，不能让改名后的链接替代原 inode。
        let fd = crate::server::game_install::deploy::regular(self.root, Path::new(&file.path))?;
        let Some(current) = stamp.restore(&fd)? else {
            return Err(invalid(format!("检查点文件已改变：{}", file.path)));
        };
        if fd.metadata()?.len() != file.size {
            return Err(invalid(format!("检查点文件长度不符：{}", file.path)));
        }
        Ok((current, digest))
    }

    pub fn record(&mut self, name: &'files str, proof: (Stamp, [u8; 32])) -> io::Result<()> {
        self.pending.push((name, proof));
        // 慢文件结束后也能尽快形成持久断点，不需要等候整批小文件。
        if self.pending.len() >= 32 || self.last.elapsed() >= Duration::from_secs(1) {
            self.flush()?;
        }
        Ok(())
    }

    // 最后不足一批的收据也须在展开结束前提交。
    pub fn flush(&mut self) -> io::Result<()> {
        // 无待提交成员时不打开事务，也不刷新已持久化的观察时间。
        if self.pending.is_empty() {
            return Ok(());
        }
        self.sync_directories()?;
        self.commit_batch()
    }

    fn sync_directories(&self) -> io::Result<()> {
        // 多个成员写入同一父目录时只需同步一次；正文同步由各工人完成。
        let mut dirs = HashSet::new();
        for (name, _) in &self.pending {
            // 工人已同步正文，新建祖先时已同步其父目录；最后同步这批叶文件的目录项。
            if dirs.insert(Path::new(name).parent()) {
                parent_of(self.root, name, false)?.sync_all()?;
            }
        }
        Ok(())
    }

    // 文件及父目录同步在先，数据库事务只能指向可恢复的正文。
    fn commit_batch(&mut self) -> io::Result<()> {
        // 保留待提交批次直到 SQLite 成功，失败可由下次实际检查点重新确定。
        self.db
            .write_transaction(|tx| {
                let mut insert = tx.prepare("INSERT INTO sophon_files VALUES(?1,?2,?3,?4)")?;
                for (name, (stamp, digest)) in &self.pending {
                    let encoded = serde_json::to_string(stamp).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
                    let changed = insert.execute(params![self.job, name, encoded, digest])?;
                    debug_assert_eq!(changed, 1);
                }
                Ok(())
            })
            .map_err(io::Error::other)?;
        // 事务成功后才准许放弃内存中的这一批证明。
        self.pending.clear();
        self.last = Instant::now();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};
    use tempfile::tempdir;

    #[test]
    fn reopen_reuses_only_a_committed_unchanged_file() -> io::Result<()> {
        let tmp = tempdir()?;
        let dir = tmp.path().join("candidate");
        fs::create_dir(&dir)?;
        let root = File::open(&dir)?;
        let database = || Database::open_at(&tmp.path().join("test.sqlite")).map_err(io::Error::other);
        let files = [ChunkFile { path: "entry".into(), size: 3, md5: String::new(), blocks: vec![] }];
        // 保留可写句柄模拟在相同 inode 上原位替换正文。
        let mut writer = File::create(dir.join("entry"))?;
        writer.write_all(b"one")?;
        let fd = File::open(dir.join("entry"))?;
        let mut checkpoint = Checkpoints::with_database(database()?, (1, "plan"), &root)?;
        checkpoint.record("entry", (Stamp::capture(&fd)?, [7; 32]))?;
        checkpoint.flush()?;
        drop(checkpoint);
        // 重开后复用已提交摘要。等长改写及不同计划都必须被拒绝。
        let restored = Checkpoints::with_database(database()?, (1, "plan"), &root)?;
        assert_eq!(restored.load(&files)?["entry"].1, [7; 32]);
        let copy = tmp.path().join("copy");
        fs::create_dir(&copy)?;
        fs::copy(dir.join("entry"), copy.join("entry"))?;
        let copied_root = File::open(copy)?;
        assert!(Checkpoints::with_database(database()?, (1, "plan"), &copied_root).is_err());
        use std::os::unix::fs::FileExt;
        writer.write_all_at(b"two", 0)?;
        assert!(restored.load(&files).is_err());
        assert!(Checkpoints::with_database(database()?, (1, "other"), &root).is_err());
        Ok(())
    }
}
