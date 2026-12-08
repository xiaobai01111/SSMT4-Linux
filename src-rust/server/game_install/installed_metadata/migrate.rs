//! 旧安装以成功历史、正式收据及原部署授权为界；升级不根据当前游戏正文生成校验值。

use super::{Job, Prepared, Sources, db_error, invalid, plan_file};
use crate::server::{
    database::Database,
    download::object_identity,
    filesystem::{FileMark, Isolation, UserDirs},
    game_install::{
        deploy, manifest,
        registry::{self, Installed},
        rules,
        uninstall::LegacySite,
        verification::INDEX,
    },
    task_cache,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{fs::File, io, path::Path};

// 已卸载的任务还可能有成功历史；缺少活跃登记时不补写、不重新认领。
fn registered(db: &Connection, id: i64) -> io::Result<Option<(Installed, Option<String>)>> {
    let sql = "SELECT i.game_id,i.folder,i.channel,i.quality,i.version,i.entry,i.plan_sha256,i.integrity_sha256
        FROM game_installations i JOIN install_history h USING(job_id)
        WHERE i.job_id=?1 AND h.kind='game' AND h.phase='complete' AND h.release_id=i.game_id";
    db.query_row(sql, [id], |r| {
        let (game_id, folder, channel, quality, version, entry, plan_sha256, index) = r.try_into()?;
        Ok((Installed { job_id: id, game_id, folder, channel, quality, version, entry, plan_sha256 }, index))
    })
    .optional()
    .map_err(|e| db_error("查找已结算旧安装", e))
}

// 仅证据缺失或冲突保留旧路径；真正的写入错误仍可诊断和重试。
fn unavailable(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists | io::ErrorKind::InvalidData | io::ErrorKind::Unsupported)
        || matches!(error.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP | libc::EXDEV))
}

pub(crate) fn migrate(db: &Database, id: i64, task: &File) -> io::Result<bool> {
    let db = db.read_connection().map_err(|e| db_error("打开旧安装迁移连接", e))?;
    let Some((row, digest)) = registered(db, id)? else { return Ok(false) };
    let dirs = UserDirs::current()?;
    // 兼容可脱机的旧安装；不能因为暂时打不开就从残留任务目录重新登记。
    match migrate_at(db, (&dirs, task), (&row, digest.as_deref())) {
        Err(error) if unavailable(&error) => Ok(false),
        result => result,
    }
}

fn migrate_at(db: &Connection, (dirs, task): (&UserDirs, &File), (row, digest): (&Installed, Option<&str>)) -> io::Result<bool> {
    // 只接受活动布局中的同一个任务目录，不从快照号推断其文件归属。
    manifest::validate_folder(&row.folder)?;
    let data = dirs.open_data_dir()?;
    let cache = task_cache::local_child(&data, "cache".as_ref())?;
    let name = row.job_id.to_string();
    let current = task_cache::local_child(&cache, name.as_ref())?;
    if object_identity(task)? != object_identity(&current)? {
        return Ok(false);
    }
    let games = task_cache::local_child(&data, "Game".as_ref())?;
    let root = task_cache::local_child(&games, name.as_ref())?;
    let receipt = registry::verified_receipt(&root, row).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let sha = (row.plan_sha256.as_str(), digest);
    let job = Job { db, id: row.job_id, sha };
    let proof = LegacySite { root: &root, receipt: &receipt, task, games: &games };
    let data_path = dirs.data_dir();
    let origin = (data_path.as_path(), &data);
    let stored = match job.find()? {
        Some(saved) => saved,
        None => import((job, row), origin, &proof)?,
    };
    // 未完成的大件改名仍会写正式目录；重放前确认原来的授权没有变化。
    if stored.stage.is_some() {
        proof.migration_body((db, row), origin)?;
    }
    stored.publish(job, (task, &root))?;
    retire_legacy_index(row, &proof, digest)?;
    Ok(true)
}

fn import((job, row): (Job<'_>, &Installed), origin: (&Path, &File), proof: &LegacySite<'_>) -> io::Result<super::storage::Stored> {
    let owner = proof.migration_body((job.db, row), origin)?;
    let prepared = old_sources((proof.task, proof.root), job.sha)?;
    // 先固化卸载身份与启动提示，再提交元数据；任一阶段中断都不回收旧证据。
    if let Some(tag) = owner {
        pin(job.db, row, tag)?;
    }
    rules::migrate_requirement(proof.root, row)?;
    prepared.save(job, proof.task)
}

// 没有旧清单并非迁移失败；直装仍可用原冻结计划逐文件验证。
fn retire_legacy_index(row: &Installed, proof: &LegacySite<'_>, digest: Option<&str>) -> io::Result<()> {
    let Some(digest) = digest else { return Ok(()) };
    // 只有拥有旧索引的原始发布凭据，才能回收其根目录里的那一份文件。
    let Ok(Some(expected)) = proof.legacy_index(row, digest) else {
        return Ok(());
    };
    retire_index(proof.root, proof.receipt, expected)
}

// 原计划及旧索引均通过登记摘要认证；不扫描或采样现在的游戏正文。
fn old_sources((task, root): (&File, &File), sha: (&str, Option<&str>)) -> io::Result<Prepared> {
    let plan = plan_file(task)?;
    let index = sha.1.map(|_| deploy::regular(root, Path::new(INDEX))).transpose()?;
    Prepared::copy((task, root), Sources { plan: (&plan, sha.0), integrity: index.as_ref().zip(sha.1) })
}

// 不用旧版凭据替换已知签名或迁移副本，即使其任务号还相同。
fn pin(db: &Connection, row: &Installed, tag: [u8; 64]) -> io::Result<()> {
    let sql = "UPDATE game_installations SET body_id=?1 WHERE job_id=?2 AND game_id=?3 AND plan_sha256=?4
        AND body_id IS NULL AND migrated_body_id IS NULL AND integrity_sha256 IS NULL";
    let n = db.execute(sql, params![tag, row.job_id, row.game_id, row.plan_sha256]).map_err(|e| db_error("固化旧安装的卸载身份", e))?;
    if n != 1 {
        return Err(invalid("旧版登记的卸载身份已经变化"));
    }
    Ok(())
}

fn retire_index(root: &File, receipt: &File, expected: [u8; 16]) -> io::Result<()> {
    let file = match deploy::regular(root, Path::new(INDEX)) {
        // 名称异常、已换绑或已经回收的源不影响已验证的持久基线。
        Err(_) => return Ok(()),
        Ok(file) => file,
    };
    if object_identity(&file)? != expected || file.metadata()?.created()? > receipt.metadata()?.created()? {
        return Ok(());
    }
    let stamp = FileMark::capture(&file)?;
    let staged = Isolation::reserve(root)?;
    staged.take(INDEX.as_ref())?;
    let moved = staged.body()?.ok_or_else(|| invalid("校验源隔离后已丢失"))?;
    // 原名发生竞争时还原替代项，绝不按同名或原 inode 的旧快照直接解除链接。
    if stamp.after_rename(&moved) {
        staged.discard(&moved)?;
    } else {
        staged.restore(INDEX.as_ref())?;
    }
    staged.sync()?;
    staged.finish()
}
