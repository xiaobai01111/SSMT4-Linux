//! 小件与大件意图一次入库。大件在私有任务目录内写完，只以不覆盖的目录改名发布。

use super::invalid;
use crate::server::{
    download::object_identity,
    filesystem::descriptor,
    game_install::{deploy, verification},
    task_cache,
};
use rusqlite::{Connection, OptionalExtension, params};
use rustix::fs::{AtFlags, Mode, OFlags, openat, statat};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};

// 每份独立判断；恰好 10 MiB 仍在 SQLite 内，不给小件创建外置目录。
pub(super) const INLINE: u64 = 10 * 1024 * 1024;
// 随机源名只能来自受管任务的暂存器，不能从绝对路径或玩家名称恢复。
const STAGE: &str = ".ssmt4-installed-";
pub(super) const CACHE: &str = "cache";

#[derive(Clone, Copy)]
pub(super) struct Sources<'a> {
    pub plan: (&'a File, &'a str),
    pub integrity: Option<(&'a File, &'a str)>,
}

// 两阶段 SQL 操作必须共用任务号、原摘要与已迁移的 SQLite 连接。
#[derive(Clone, Copy)]
pub(super) struct Job<'a> {
    pub db: &'a Connection,
    pub id: i64,
    pub sha: (&'a str, Option<&'a str>),
}

// 此处仅读取意图与归属，不为重放分配条目正文大小的 BLOB。
pub(super) struct Stored {
    pub stage: Option<String>,
    pub cache: Option<[u8; 16]>,
    replay: bool,
}

impl Job<'_> {
    pub fn find(self) -> io::Result<Option<Stored>> {
        // 不把同任务但摘要不同的记录当作缺失；否则可能覆盖上一代发布。
        let sql = "SELECT stage_name, cache_id, plan_sha256=?2 AND integrity_sha256 IS ?3
            FROM game_installed_metadata WHERE job_id=?1";
        let row = self.db.query_row(sql, params![self.id, self.sha.0, self.sha.1], |r| r.try_into()).optional();
        match row.map_err(|e| super::db_error("读取安装元数据意图", e))? {
            Some((stage, cache, true)) => Ok(Some(Stored { stage, cache, replay: true })),
            Some((_, _, false)) => Err(invalid("安装元数据摘要与本次登记不符")),
            None => Ok(None),
        }
    }
}

pub(super) fn checked_copy((source, sha): (&File, &str), len: u64, mut out: impl Write) -> io::Result<()> {
    let mut sha256 = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    // 摘要跟随实际交给持久层的字节，不把输入路径先散列再重新打开。
    // 多读一个字节可区分恰好达到界限与文件在读取期间增长。
    let mut limited = source.take(len + 1);
    loop {
        let n = limited.read(&mut buffer).map_err(|e| super::at("读取原安装元数据", e))?;
        if n == 0 {
            break;
        }
        out.write_all(&buffer[..n]).map_err(|e| super::at("写入认证的安装元数据", e))?;
        sha256.update(&buffer[..n]);
    }
    if limited.limit() != 1 || !verification::matches_hex(&sha256.finalize(), sha) {
        return Err(invalid("安装元数据与冻结摘要不符"));
    }
    Ok(())
}

// 每项只保存其正文或相对路径；两个格式共用同一套硬限额。
struct Item {
    bytes: Option<Vec<u8>>,
    path: Option<&'static str>,
}

impl Item {
    fn capture((source, len): ((&File, &str), u64), stage: Option<&Draft>, path: &'static str) -> io::Result<Self> {
        if len > INLINE {
            // 大件直接散列并写向受管 FD，文件长度不影响进程内的缓冲空间。
            let stage = stage.ok_or_else(|| invalid("缺少安装元数据暂存目录"))?;
            let leaf = path.strip_prefix("cache/").ok_or_else(|| invalid("安装元数据路径无效"))?;
            let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
            let fd =
                openat(&stage.dir, leaf, flags, Mode::RUSR | Mode::WUSR).map_err(|e| super::at("创建外置安装元数据暂存文件", e.into()))?;
            let mut f = File::from(fd);
            checked_copy(source, len, &mut f)?;
            f.sync_all().map_err(|e| super::at("同步外置安装元数据暂存文件", e))?;
            return Ok(Self { bytes: None, path: Some(path) });
        }
        let mut bytes = Vec::with_capacity(len as usize);
        checked_copy(source, len, &mut bytes)?;
        Ok(Self { bytes: Some(bytes), path: None })
    }
}

// 冻结计划和完整性索引的源文件都受原 512 MiB 格式上限约束。
pub(super) fn length(f: &File) -> io::Result<u64> {
    let len = f.metadata().map_err(|e| super::at("测量安装元数据长度", e))?.len();
    if len > verification::LIMIT {
        return Err(invalid("安装元数据超出读取限额"));
    }
    Ok(len)
}

pub(super) struct Prepared {
    plan: Item,
    index: Option<Item>,
    stage: Option<Draft>,
}

impl Prepared {
    pub fn copy((task, root): (&File, &File), src: Sources<'_>) -> io::Result<Self> {
        let len = length(src.plan.0)?;
        let index_len = src.integrity.map(|(f, _)| length(f)).transpose()?;
        let stage = start_stage((task, root), len > INLINE || index_len.is_some_and(|n| n > INLINE))?;
        let plan = Item::capture((src.plan, len), stage.as_ref(), "cache/plan.json")?;
        let index =
            src.integrity.zip(index_len).map(|source| Item::capture(source, stage.as_ref(), "cache/integrity.jsonl")).transpose()?;
        Ok(Self { plan, index, stage })
    }

    // 意图提交前暂存目录仍由本次写入独占；提交后则只能据此重放。
    pub fn save(self, job: Job<'_>, task: &File) -> io::Result<Stored> {
        let (stage, cache) = keep_stage(task, self.stage)?;
        let sql = "INSERT INTO game_installed_metadata(job_id,plan_sha256,plan_bytes,plan_path,
            integrity_sha256,integrity_bytes,integrity_path,cache_id,stage_name)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)";
        let index_bytes = self.index.as_ref().and_then(|i| i.bytes.as_deref());
        let index_path = self.index.as_ref().and_then(|i| i.path);
        let (plan, integrity) = job.sha;
        let values = params![job.id, plan, self.plan.bytes, self.plan.path, integrity, index_bytes, index_path, cache, stage];
        let inserted = job.db.execute(sql, values);
        inserted.map_err(|e| super::db_error("登记安装元数据与外置意图", e))?;
        Ok(Stored { stage, cache, replay: false })
    }
}

struct Draft {
    temporary: tempfile::TempDir,
    name: String,
    dir: File,
}

fn start_stage((task, root): (&File, &File), large: bool) -> io::Result<Option<Draft>> {
    if !large {
        return Ok(None);
    }
    // cache 可能正是旧版正文或用户同名物件，包括链接和同卷上的挂载别名。
    match statat(root, CACHE, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, "正式游戏目录已有 cache，未覆盖该对象")),
        Err(rustix::io::Errno::NOENT) => (),
        Err(e) => return Err(e.into()),
    }
    // 冻结计划可能包含介质地址，正式缓存根与未完成的暂存目录同样私有。
    let temporary =
        tempfile::Builder::new().prefix(STAGE).rand_bytes(16).permissions(Permissions::from_mode(0o700)).tempdir_in(descriptor(task))?;
    let name = temporary.path().file_name().and_then(|n| n.to_str()).ok_or_else(|| invalid("安装元数据暂存目录名无效"))?.to_owned();
    let dir = task_cache::local_child(task, name.as_ref())?;
    Ok(Some(Draft { temporary, name, dir }))
}

type CacheStage = (Option<String>, Option<[u8; 16]>);
fn keep_stage(task: &File, stage: Option<Draft>) -> io::Result<CacheStage> {
    let Some(Draft { temporary, name, dir }) = stage else { return Ok((None, None)) };
    dir.sync_all()?;
    let id = object_identity(&dir)?;
    // 暂存文件和目录项先落盘；数据库记录不能引用未同步的源。
    task.sync_all()?;
    // SQLite 提交结果不明时也不能由 TempDir 析构撤销可能已登记的源目录。
    let _ = temporary.keep();
    Ok((Some(name), Some(id)))
}

// 外置正文认证和原文件绑定是独立屏障；SQLite 不授权覆盖已有目录。

impl Stored {
    pub fn publish(self, job: Job<'_>, dirs: (&File, &File)) -> io::Result<()> {
        // 已经拷贝过的正文可能在重启期间被改动，成功登记前仍按原摘要核对。
        if let Some(name) = &self.stage {
            self.expose(dirs, name)?;
        }
        if self.replay && self.cache.is_some() {
            verify_external(job, dirs.1)?;
        }
        match self.stage {
            Some(name) => finish(job, &name),
            None => Ok(()),
        }
    }

    fn expose(&self, (task, root): (&File, &File), name: &str) -> io::Result<()> {
        // 复用部署的同卷、无覆盖改名；源已不在时只接受原来持有的目标身份。
        deploy::staged_name(STAGE, name)?;
        let expected = self.cache.ok_or_else(|| invalid("安装元数据缺少目录归属"))?;
        let result = deploy::relocate((task, name), (root, CACHE), expected);
        result.map_err(|e| super::at("发布外置安装元数据", e))?;
        Ok(())
    }
}

fn finish(job: Job<'_>, name: &str) -> io::Result<()> {
    // 只有查验完成并同步两个父目录，校验端才允许使用此持久位置。
    let sql = "UPDATE game_installed_metadata SET stage_name=NULL WHERE job_id=?1 AND stage_name=?2";
    let changed = job.db.execute(sql, params![job.id, name]).map_err(|e| super::db_error("结清安装元数据发布意图", e))?;
    if changed != 1 {
        return Err(invalid("安装元数据发布意图已变化"));
    }
    Ok(())
}

// 重放只读已发布副本，不重新选择临时源，也不重新给文件签摘要。
fn verify_external(job: Job<'_>, root: &File) -> io::Result<()> {
    // 布局迁移可合法改变 inode；收据固定正式根，文件有效性只看原摘要。
    let sql = "SELECT plan_path, integrity_path FROM game_installed_metadata WHERE job_id=?1";
    let (plan, index): (Option<String>, Option<String>) =
        job.db.query_row(sql, [job.id], |r| r.try_into()).map_err(|e| super::db_error("读取外置安装元数据位置", e))?;
    for (path, digest) in [plan.zip(Some(job.sha.0)), index.zip(job.sha.1)].into_iter().flatten() {
        let source = deploy::regular(root, Path::new(&path))?;
        checked_copy((&source, digest), length(&source)?, io::sink())?;
    }
    Ok(())
}
