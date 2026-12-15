//! 枚举只访问冻结成员及明确的任务日志。一次事务、一次解析计划，逐件写入清单。

use super::{candidate, invalid};
use crate::server::{
    download::{CacheTransfer, object_identity},
    filesystem::{FileMark, descriptor},
    game_install::{deploy::CacheDeployment, installer, service::PROGRESS_FILE, transfer::Frozen},
    task_cache,
};
use rusqlite::{Connection, Statement, params};
use std::{
    fs::{File, Permissions},
    io,
    os::unix::fs::PermissionsExt,
    path::Path,
};

pub(super) const STAGE: &str = ".game-retire-";

// 只有公开入口管理事务。包括空清单在内，任何失败都不能暴露一份不完整的完成标记。
pub(crate) fn snapshot(db: &Connection, root: &Path, (id, progress): (i64, Option<&FileMark>)) -> io::Result<()> {
    if super::prepared(db, id)? {
        return Ok(());
    }
    let (_, task) = task_cache::open_task(root, id)?;
    let tx = db.unchecked_transaction().map_err(io::Error::other)?;
    capture(&tx, (root, &task), (id, progress))?;
    let committed = tx.commit();
    committed.map_err(io::Error::other)
}

fn capture(db: &Connection, (root, task): (&Path, &File), (id, progress): (i64, Option<&FileMark>)) -> io::Result<()> {
    let attempt = super::scope(db, id, task)?;
    let evidence = Frozen::inspect((root, id), task.try_clone()?, db);
    // 元数据与介质快照完整后，损坏或缺失的旧计划只能产生空清单，绝不转而盲扫。
    let frozen = candidate(evidence)?;
    // 同卷暂存保证单次 rename 交接；目录项先于数据库提交同步，重启可以重开同一对象。
    let dir = tempfile::Builder::new()
        .prefix(STAGE)
        .rand_bytes(16)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(descriptor(task))?
        .keep();
    let name = dir.file_name().and_then(|s| s.to_str()).ok_or_else(invalid)?;
    let stage = task_cache::local_child(task, name.as_ref())?;
    task.sync_all()?;
    let insert = "INSERT INTO game_retirements(job_id,stage_name,stage_id) VALUES(?1,?2,?3)";
    let saved = db.execute(insert, params![id, name, object_identity(&stage)?]).map_err(io::Error::other);
    // 首次登记之前崩溃最多遗留一个空目录，后续不得通过扫描前缀认领。
    let result = saved.and_then(|_| match frozen {
        Some((frozen, plan)) => collect(db, (&frozen, &plan), (task, attempt.as_deref(), progress)),
        None => Ok(()),
    });
    if result.is_err() {
        crate::server::filesystem::remove_held_dir(task, name, &stage)?;
        task.sync_all()?;
    }
    result
}

// 父日志与子传输共享一条预编译写入语句，但各自必须提交实际持有的父目录身份。
fn collect(
    db: &Connection,
    (frozen, plan): (&Frozen, &File),
    (task, attempt, progress): (&File, Option<&str>, Option<&FileMark>),
) -> io::Result<()> {
    let sql = "INSERT INTO game_retirement_files(job_id,member,parent,name,stamp) VALUES(?1,?2,?3,?4,?5)";
    let mut insert = db.prepare(sql).map_err(io::Error::other)?;
    let id = frozen.parent();
    let parent = object_identity(task)?;
    // 使用采样时的印记，不因发布时同名文件已被替换而为其重新签发删除权。
    if let Some(mark) = progress {
        record_mark(&mut insert, (id, -1, parent), (PROGRESS_FILE, mark))?;
    }
    let mut visit = |name: &str, file: &File| record(&mut insert, (id, -1, parent), (name, file));
    visit("plan.json", plan)?;
    deployment(frozen, (task, attempt), &mut visit)?;
    members(&mut insert, frozen, task)
}

fn deployment(
    frozen: &Frozen,
    (task, attempt): (&File, Option<&str>),
    mut visit: impl FnMut(&str, &File) -> io::Result<()>,
) -> io::Result<()> {
    // 部署授权缺失时不能认领同名文件；旧安装若原本没有部署证据，也不从盘上重建。
    let held = CacheDeployment::load((frozen.root(), task), (frozen.parent(), frozen.digest()));
    let Some(deploy) = candidate(held)?.flatten().filter(|d| d.has_publication_receipt()) else {
        return Ok(());
    };
    visit("deploy.json", &deploy.file)?;
    // 旧索引已改名到正式根时这里自然为空；不能把那个路径放进缓存隔离清单。
    if let Some((name, index)) = candidate(deploy.staged_index(task))?.flatten() {
        visit(name, &index)?;
    }
    // 只有实际执行过的向导才有可核合的尝试令牌；不以目录里碰巧出现的文件补签。
    let Some(token) = attempt else { return Ok(()) };
    installer::retire_attempt(task, (frozen.digest(), token), &mut visit)?;
    let media = installer::retire_media(task, (frozen.digest(), frozen.plan()), deploy.wizard_roots());
    if let Some(file) = candidate(media)?.flatten() {
        visit("installer-media.json", &file)?;
    }
    Ok(())
}

fn members(insert: &mut Statement<'_>, frozen: &Frozen, task: &File) -> io::Result<()> {
    let Some(transfers) = candidate(task_cache::local_child(task, "transfers".as_ref()))? else {
        return Ok(());
    };
    let id = frozen.parent();
    let base = frozen.root().join(id.to_string()).join("transfers");
    // 冻结成员集给出硬边界，目录中的额外编号和用户文件名永远不参与遍历。
    for index in 0..frozen.plan().assets.len() {
        let member = i64::try_from(index).map_err(io::Error::other)?;
        CacheTransfer::retire_at((frozen, index), (&base, &transfers), |parent, name, file| {
            record(insert, (id, member, parent), (name, file))
        })?;
    }
    Ok(())
}

// 每个游标仅持有一个当前成员；不会在内存里复制整份安装的路径、请求或网络地址。
fn record(stmt: &mut Statement<'_>, (id, member, parent): (i64, i64, [u8; 16]), (name, file): (&str, &File)) -> io::Result<()> {
    record_mark(stmt, (id, member, parent), (name, &FileMark::capture(file)?))
}

fn record_mark(stmt: &mut Statement<'_>, (id, member, parent): (i64, i64, [u8; 16]), (name, mark): (&str, &FileMark)) -> io::Result<()> {
    if mark.directory || !mark.ordinary_leaf() {
        return Ok(());
    }
    let stored = stmt.execute(params![id, member, parent, name, serde_json::to_string(mark)?]);
    stored.map(drop).map_err(io::Error::other)
}
