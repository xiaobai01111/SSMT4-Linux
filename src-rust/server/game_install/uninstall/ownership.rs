//! 根收据证明任务而不是某个同名子目录。
//! 只能认领发布时固定的本体，或从它复制的迁移副本。

use super::{Installed, Site, conflict, disk::identity};
use crate::server::{download::object_identity, filesystem::open_existing, game_install::layout, task_cache};
use rusqlite::{Connection, params};
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, BufReader, Read},
};

pub(super) type Tag = [u8; 64];
type OldId = [u8; 16];

// 所在卷不能提供出生时间不妨碍安装。
// 不能核准删除时返回 NULL，而非把 inode 单独当作授权。
pub(crate) fn body_id(root: &File, body: &File) -> io::Result<Option<[u8; 64]>> {
    let joined = || -> io::Result<Tag> {
        let mut tag = [0u8; 64];
        tag[..32].copy_from_slice(&identity(root)?);
        tag[32..].copy_from_slice(&identity(body)?);
        Ok(tag)
    };
    match joined() {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(None),
        result => result.map(Some),
    }
}

pub(super) struct Owner {
    primary: Option<Tag>,
    copy: Option<Tag>,
    legacy: bool,
}

impl Owner {
    // 读取同一行中两套身份及兼容级别，
    // 任何损坏的 BLOB 长度都由 SQLite 解码器拒绝。
    pub fn fields((primary, copy, legacy): (Option<Tag>, Option<Tag>, bool)) -> Self {
        Self { primary, copy, legacy }
    }

    pub fn unbound(&self) -> bool {
        self.primary.is_none() && self.copy.is_none()
    }
    pub fn load(db: &Connection, row: &Installed) -> io::Result<Self> {
        let sql = "SELECT body_id,migrated_body_id,integrity_sha256 IS NULL FROM game_installations
            WHERE game_id=?1 AND job_id=?2 AND plan_sha256=?3";
        let found = db.query_row(sql, params![row.game_id, row.job_id, row.plan_sha256], |r| r.try_into().map(Self::fields));
        found.map_err(io::Error::other)
    }

    pub fn check(&self, site: &Site<'_>, body: &File) -> io::Result<Tag> {
        self.authorize((&site.root, body), || legacy(site, body))
    }

    fn authorize(&self, (root, body): (&File, &File), proof: impl FnOnce() -> io::Result<()>) -> io::Result<Tag> {
        let tag = body_id(root, body)?.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "当前卷不能证明目录身份"))?;
        if self.primary == Some(tag) || self.copy == Some(tag) {
            return Ok(tag);
        }
        // 有过新式凭据的任务永不降级，也不能只凭当前目录名重新认领。
        if !self.legacy || !self.unbound() {
            return Err(conflict());
        }
        proof().map_err(|error| {
            io::Error::new(io::ErrorKind::InvalidData, format!("旧版安装缺少可核实的原始本体凭据，不能安全卸载：{error}"))
        })?;
        Ok(tag)
    }
}

// 只为没有新式身份的 V5 安装补签；其余登记必须已经拥有当前所在卷的身份。
pub(crate) fn migration_body(
    db: &Connection,
    row: &Installed,
    (root, receipt, task, games): (&File, &File, &File, &File),
) -> io::Result<Option<Tag>> {
    // 路径从已核对的安装登记获取；不打开入口，坏掉的游戏仍可以卸载。
    let owner = Owner::load(db, row)?;
    task_cache::local_child(root, layout::PREFIX.as_ref())?;
    let body = task_cache::local_child(root, row.folder.as_ref())?;
    // 已有签名的安装不得因迁移丢失过程日志而降级为按名称认领。
    let tag = owner.authorize((root, &body), || legacy_at(row, (task, games), (root, &body, receipt)).map(|_| ()))?;
    Ok(owner.unbound().then_some(tag))
}

pub(crate) fn legacy_index(
    row: &Installed,
    (root, receipt, task, games): (&File, &File, &File, &File),
    digest: &str,
) -> io::Result<Option<OldId>> {
    // 同一旧发布证明可认领根索引；正文经过跨卷搬迁后不复用这个磁盘身份。
    let body = task_cache::local_child(root, row.folder.as_ref())?;
    let proof = legacy_at(row, (task, games), (root, &body, receipt))?;
    Ok(proof.integrity.filter(|i| i.digest == digest).map(|i| i.staged.file))
}

#[derive(Deserialize)]
struct Candidate {
    inode: OldId,
}
#[derive(Deserialize)]
struct Published {
    file: OldId,
}
// 校验索引后来才进入部署日志；最早的 V5 记录没有这份证明。
#[derive(Deserialize)]
struct IndexProof {
    staged: Published,
    digest: String,
}
#[derive(Deserialize)]
struct Original {
    id: i64,
    sha: String,
    task: OldId,
    games: OldId,
    candidate: Candidate,
    game: OldId,
    receipt: Published,
    integrity: Option<IndexProof>,
}

// V5 的完成事务之前已持久化候选、正文与原始收据身份；
// 只解析这一小份日志，不重读整份计划。
fn legacy(site: &Site<'_>, body: &File) -> io::Result<()> {
    let data = open_existing(site.data)?;
    let cache = task_cache::local_child(&data, "cache".as_ref())?;
    let name = site.row.job_id.to_string();
    let task = task_cache::local_child(&cache, name.as_ref())?;
    let games = task_cache::local_child(&data, "Game".as_ref())?;
    legacy_at(site.row, (&task, &games), (&site.root, body, &site.receipt()?)).map(|_| ())
}

fn legacy_at(row: &Installed, (task, games): (&File, &File), (root, body, receipt): (&File, &File, &File)) -> io::Result<Original> {
    let journal = task_cache::open_record(task, "deploy.json".as_ref())?.ok_or_else(conflict)?;
    // 旧日志只含少量授权字段，上限也适用于读取期间追加的数据。
    const LIMIT: u64 = 64 * 1024;
    if journal.metadata()?.len() > LIMIT {
        return Err(conflict());
    }
    let proof: Original = serde_json::from_reader(BufReader::new(journal.take(LIMIT + 1)))?;
    // 日志中的任务目录和 Game 父目录必须仍是原来的对象，不能跨任务搬用。
    let expected = (row.job_id, row.plan_sha256.as_str(), object_identity(task)?, object_identity(games)?);
    if expected != (proof.id, proof.sha.as_str(), proof.task, proof.games) {
        return Err(conflict());
    }
    // 同名目录或复制的收据即使内容一致也不是 V5 发布的那组对象。
    if body.metadata()?.created()? > receipt.metadata()?.created()? {
        return Err(conflict());
    }
    let seen = (object_identity(root)?, object_identity(body)?, object_identity(receipt)?);
    if seen != (proof.candidate.inode, proof.game, proof.receipt.file) {
        return Err(conflict());
    }
    Ok(proof)
}
