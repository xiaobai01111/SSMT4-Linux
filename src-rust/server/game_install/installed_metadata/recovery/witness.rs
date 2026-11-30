//! 指纹记录未核验的活动现场，不是用于还原或授予卸载权的证据。
//! 将数据库与磁盘分开摘要，允许恢复流程辨认仅补回原件的中断发布。
use super::{INDEX, PLAN, Source, cache_parent, deploy, invalid, metadata, registry, removal, storage, uninstall, verification};
use crate::checksum;
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

pub(super) fn capture(source: &Source<'_>, game: &str) -> io::Result<String> {
    // 连回执和内容都不可安全读取时只报告差异，不产生可复用的现场指纹。
    let row = registry::lookup(source.db, game)?.ok_or_else(|| invalid("游戏登记不一致"))?;
    let (root, binding, marker) = uninstall::recovery_binding(source.data, &row)?;
    let mut database = Sha256::new();
    database.update(serde_json::to_vec(&row)?);
    // 数据库登记和磁盘身份分别取证，才能区分原件缺失与恢复计划已过期。
    let mut disk = Sha256::new();
    disk.update(binding);
    disk.update(serde_json::to_vec(&marker)?);
    hash_registration(source.db, row.job_id, &mut database)?;
    // 单独绑定内联与外置形态，即使原件字节相同也能检出登记位置变化。
    let paths: Option<(bool, bool, bool, bool)> = source
        .db
        .query_row(
            "SELECT plan_path IS NOT NULL,integrity_path IS NOT NULL,plan_bytes IS NOT NULL,integrity_bytes IS NOT NULL
         FROM game_installed_metadata WHERE job_id=?1",
            [row.job_id],
            |r| r.try_into(),
        )
        .optional()
        .map_err(io::Error::other)?;
    if let Some((plan, index, inline_plan, inline_index)) = paths {
        database.update([plan, index, inline_plan, inline_index].map(u8::from));
        hash_inline(source.db, row.job_id, (&mut database, inline_plan, inline_index))?;
        hash_external(&root, &mut disk, (plan, index))?;
    }
    Ok(format!("{}:{}", checksum::hex(database.finalize()), checksum::hex(disk.finalize())))
}

// 登记或未决卸载变化会使旧计划过期；不把内容或路径作为诊断输出。
fn hash_registration(db: &Connection, job: i64, digest: &mut Sha256) -> io::Result<()> {
    type Registration = (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);
    let fields: Registration = db.query_row(
        "SELECT i.required_launcher,hex(i.body_id),hex(i.migrated_body_id),i.integrity_sha256,m.plan_sha256,m.integrity_sha256,m.stage_name
         FROM game_installations i LEFT JOIN game_installed_metadata m USING(job_id) WHERE i.job_id=?1",
        [job], |r| r.try_into(),
    ).map_err(io::Error::other)?;
    digest.update(serde_json::to_vec(&fields)?);
    digest.update([u8::from(removal(db, job)?)]);
    Ok(())
}

// 内联原件按 BLOB 的字节流取证，不在内存中复制整个校验索引。
fn hash_inline(db: &Connection, job: i64, (digest, plan, index): (&mut Sha256, bool, bool)) -> io::Result<()> {
    for (exists, col) in [(plan, "plan_bytes"), (index, "integrity_bytes")] {
        if !exists {
            continue;
        }
        let blob = db.blob_open("main", "game_installed_metadata", col, job, true).map_err(io::Error::other)?;
        digest.update((blob.len() as u64).to_le_bytes());
        checksum::update(blob, digest)?;
    }
    Ok(())
}

fn hash_external(root: &File, digest: &mut Sha256, (plan, index): (bool, bool)) -> io::Result<()> {
    if !plan && !index {
        return Ok(());
    }
    let cache = cache_parent(root)?;
    // 父目录本身也是证据；同名新目录中的同字节文件不得继承旧计划。
    digest.update(serde_json::to_vec(&metadata::installs::disk_identity(&cache)?)?);
    if plan {
        hash_leaf(&cache, PLAN, digest)?;
    }
    if index {
        hash_leaf(&cache, INDEX, digest)?;
    }
    Ok(())
}

fn hash_leaf(cache: &File, leaf: &str, digest: &mut Sha256) -> io::Result<()> {
    let file = match deploy::regular(cache, Path::new(leaf)) {
        Ok(file) => file,
        // 仅丢失可补回；读取错误不能伪装成空或缺失。
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            digest.update([0]);
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    digest.update([1]);
    digest.update(storage::length(&file)?.to_le_bytes());
    checksum::update(file.take(verification::LIMIT + 1), digest)
}
