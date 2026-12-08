//! 根收据证明任务而不是某个同名子目录。
//! 只能认领发布时固定的本体，或从它复制的迁移副本。

use super::{
    DIRECTORY, Installed, Site, VOLUME, conflict,
    disk::{Volume, device, identity},
    evidence, evidence_error,
};
use crate::server::{download::object_identity, game_install::layout, task_cache};
use rusqlite::{Connection, params};
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, BufReader, Read},
    path::Path,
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

// 两个已登记对象的 inode 与出生时间都不变时，才核对旧设备号。
pub(super) fn binding_device(live: &Tag, saved: &Tag) -> Option<u64> {
    let old = device(saved);
    (device(&saved[32..]) == old && saved[8..32] == live[8..32] && saved[40..] == live[40..]).then_some(old)
}

pub(super) fn require_tag(root: &File, body: &File) -> io::Result<Tag> {
    body_id(root, body).map_err(evidence_error(DIRECTORY))?.ok_or_else(|| evidence(DIRECTORY))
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

    pub fn check(&self, site: &Site<'_>, (body, receipt): (&File, &File), (volume, live): (&Volume<'_>, Tag)) -> io::Result<(Tag, bool)> {
        self.authorize(volume, live, || legacy(site, (body, receipt), volume))
    }

    fn authorize(&self, volume: &Volume<'_>, live: Tag, legacy: impl FnOnce() -> io::Result<()>) -> io::Result<(Tag, bool)> {
        let mut wrong_device = false;
        for (tag, copy) in [(self.primary, false), (self.copy, true)] {
            let Some(tag) = tag else { continue };
            let Some(saved) = binding_device(&live, &tag) else { continue };
            if volume.accepts(saved)? {
                return Ok((tag, copy));
            }
            wrong_device = true;
        }
        if wrong_device {
            return Err(evidence(VOLUME));
        }
        // 有过新式凭据的任务永不降级，也不能只凭当前目录名重新认领。
        if !self.legacy || !self.unbound() {
            return Err(evidence(DIRECTORY));
        }
        legacy().map_err(evidence_error(DIRECTORY))?;
        Ok((live, false))
    }
}

// 旧部署日志中的父目录和收据都由调用者固定，不能从日志内的路径重新打开。
pub(crate) struct LegacySite<'a> {
    pub root: &'a File,
    pub receipt: &'a File,
    pub task: &'a File,
    pub games: &'a File,
}

impl LegacySite<'_> {
    // 只为没有新式身份的 V5 安装补签；其余登记必须已有当前卷的身份。
    pub fn migration_body(&self, (db, row): (&Connection, &Installed), (path, data): (&Path, &File)) -> io::Result<Option<Tag>> {
        let owner = Owner::load(db, row)?;
        task_cache::local_child(self.root, layout::PREFIX.as_ref())?;
        // 不打开入口；坏掉的游戏仍可以卸载。
        let body = task_cache::local_child(self.root, row.folder.as_ref())?;
        let tag = require_tag(self.root, &body)?;
        let volume = Volume::open(path, data)?;
        // 已有签名的安装不得因迁移丢失过程日志而降级为按名称认领。
        owner.authorize(&volume, tag, || self.proof(row, &body, |file, id| volume.matches_packed(file, id)).map(drop))?;
        Ok(owner.unbound().then_some(tag))
    }

    pub fn legacy_index(&self, row: &Installed, digest: &str) -> io::Result<Option<OldId>> {
        // 同一旧发布证明可认领根索引；正文经过跨卷搬迁后不复用这个磁盘身份。
        let body = task_cache::local_child(self.root, row.folder.as_ref())?;
        let proof = self.proof(row, &body, |file, expected| Ok(object_identity(file)? == expected))?;
        Ok(proof.integrity.filter(|i| i.digest == digest).map(|i| i.staged.file))
    }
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
fn legacy(site: &Site<'_>, (body, receipt): (&File, &File), volume: &Volume<'_>) -> io::Result<()> {
    let cache = task_cache::local_child(&site.data, "cache".as_ref())?;
    let task = task_cache::local_child(&cache, site.row.job_id.to_string().as_ref())?;
    let games = task_cache::local_child(&site.data, "Game".as_ref())?;
    LegacySite { root: &site.root, receipt, task: &task, games: &games }
        .proof(site.row, body, |file, id| volume.matches_packed(file, id))
        .map(drop)
}

impl LegacySite<'_> {
    fn proof(&self, row: &Installed, body: &File, matches: impl Fn(&File, OldId) -> io::Result<bool>) -> io::Result<Original> {
        let journal = task_cache::open_record(self.task, "deploy.json".as_ref())?.ok_or_else(conflict)?;
        // 旧日志只含少量授权字段，上限也适用于读取期间追加的数据。
        const LIMIT: u64 = 64 * 1024;
        if journal.metadata()?.len() > LIMIT {
            return Err(conflict());
        }
        let proof: Original = serde_json::from_reader(BufReader::new(journal.take(LIMIT + 1)))?;
        // 日志中的任务目录和 Game 父目录必须仍是原来的对象，不能跨任务搬用。
        if (row.job_id, row.plan_sha256.as_str()) != (proof.id, proof.sha.as_str())
            || !matches(self.task, proof.task)?
            || !matches(self.games, proof.games)?
        {
            return Err(conflict());
        }
        // 同名目录或复制的收据即使内容一致也不是 V5 发布的那组对象。
        let published = self.receipt.metadata()?.created()?;
        if body.metadata()?.created()? > published || self.root.metadata()?.created()? > published {
            return Err(conflict());
        }
        if !matches(self.root, proof.candidate.inode)? || !matches(body, proof.game)? || !matches(self.receipt, proof.receipt.file)? {
            return Err(conflict());
        }
        Ok(proof)
    }
}
