//! 迁移只从已证明的源目录 FD 复制正文；
//! 目的身份在私有暂存树内取得，而不是切换后认领同名目录。

use super::{
    Installed, Site, body_id, conflict,
    disk::Volume,
    ownership::{Owner, Tag},
};
use crate::server::{config::database_file_exists, database, game_install::layout, task_cache};
use rusqlite::{Connection, TransactionBehavior, params};
use std::{
    collections::HashMap,
    fs::File,
    io,
    path::{Path, PathBuf},
};

struct Copy {
    row: Installed,
    from: Tag,
    live_from: Tag,
    to: Option<Tag>,
}

// 路径索引只决定是否尝试验证；
// 没有获证的项绝不能只凭这个键进入 moved。
#[derive(Default)]
pub(crate) struct Rebind {
    origin: PathBuf,
    data: Option<File>,
    pending: HashMap<PathBuf, (Installed, Owner)>,
    moved: Vec<Copy>,
}

fn decoded(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Installed, Owner)> {
    let (game_id, job_id, folder, channel, quality, version, entry, plan_sha256, primary, copy, legacy) = r.try_into()?;
    let row = Installed { game_id, job_id, folder, channel, quality, version, entry, plan_sha256 };
    Ok((row, Owner::fields((primary, copy, legacy))))
}

impl Rebind {
    pub(crate) fn capture(origin: &Path, data: &File, config: &File) -> io::Result<Self> {
        let mut result = Self { origin: origin.to_owned(), data: Some(data.try_clone()?), ..Self::default() };
        if !database_file_exists(config, crate::development_resources().is_some())? {
            return Ok(result);
        }
        let db = database::Database::open_read_only_in(config).map_err(io::Error::other)?;
        let db = db.read_connection().map_err(io::Error::other)?;
        if database::initialized_table(db, "game_installations").map_err(io::Error::other)? {
            result.catalog(db)?;
        }
        Ok(result)
    }

    fn catalog(&mut self, db: &Connection) -> io::Result<()> {
        let sql = "SELECT game_id,job_id,folder,channel,quality,version,entry,plan_sha256,body_id,migrated_body_id,
            integrity_sha256 IS NULL FROM game_installations";
        let mut query = db.prepare(sql).map_err(io::Error::other)?;
        // 复制器按真实树逐级遇到目录，而不是遍历数据库提供的任意路径。
        let games = self.origin.join("Game");
        for entry in query.query_map([], decoded).map_err(io::Error::other)? {
            let (row, owner) = entry.map_err(io::Error::other)?;
            layout::check_folder(&row.folder)?;
            self.pending.insert(games.join(row.job_id.to_string()).join(&row.folder), (row, owner));
        }
        Ok(())
    }

    pub(crate) fn source(&mut self, path: &Path, destination_parent: &File) -> io::Result<Option<File>> {
        let Some((row, owner)) = self.pending.remove(path) else {
            return Ok(None);
        };
        let data = self.data.as_ref().ok_or_else(conflict)?;
        let site = Site::locate_in(data.try_clone()?, &row)?;
        let body = site.source()?;
        let Some((from, live_from)) = source_binding((&site, &self.origin), &owner, &body)? else {
            return Ok(None);
        };
        // 截获这一对目录时目的端仍是新建的空目录，复制器将直接遍历返回的源句柄。
        let target = task_cache::local_child(destination_parent, row.folder.as_ref())?;
        let to = body_id(destination_parent, &target)?;
        self.moved.push(Copy { row, from, live_from, to });
        Ok(Some(body))
    }

    pub(crate) fn commit_copies(self, data: &File, config: &File) -> io::Result<()> {
        // 不涉及已签发本体时不打开写连接；
        // 配置移动但主根不动也不重签。
        if self.moved.is_empty() {
            return Ok(());
        }
        let mut db = database::Database::open_recovery_in(config).map_err(io::Error::other)?;
        let db = db.connection().map_err(io::Error::other)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(io::Error::other)?;
        let original = self.data.as_ref().ok_or_else(conflict)?;
        // 一次校验、一次提交。
        // 若配置位置不动仍保留原卷证明，布局索引改名前中断能安全重试。
        for copied in self.moved {
            copied.persist(&tx, (original, data))?;
        }
        let committed = tx.commit();
        committed.map_err(io::Error::other)
    }
}

fn source_binding((site, origin): (&Site<'_>, &Path), owner: &Owner, body: &File) -> io::Result<Option<(Tag, Tag)>> {
    // 无法辨认的旧版本仍可作为普通用户文件迁移，但不签发任何新卷删除授权。
    let volume = Volume::open(origin, &site.data)?;
    let receipt = site.receipt();
    let Some(live) = body_id(&site.root, body)? else {
        return if owner.unbound() { Ok(None) } else { Err(conflict()) };
    };
    match receipt.and_then(|receipt| owner.check(site, (body, &receipt), (&volume, live))) {
        Ok((saved, _)) => Ok(Some((saved, live))),
        Err(_) if owner.unbound() => Ok(None),
        Err(error) => Err(error),
    }
}

impl Copy {
    fn observed(&self, data: &File) -> io::Result<Option<Tag>> {
        let site = Site::locate_in(data.try_clone()?, &self.row)?;
        site.receipt()?;
        body_id(&site.root, &site.source()?)
    }

    fn persist(&self, db: &Connection, (source, stage): (&File, &File)) -> io::Result<()> {
        if self.observed(source)? != Some(self.live_from) || self.observed(stage)? != self.to {
            return Err(conflict());
        }
        // 就算配置树单独暂存，行也须匹配复制时的登记，
        // 不得把旧布局的来源身份赋予新任务。
        let sql = "UPDATE game_installations SET body_id=?1,migrated_body_id=?2 WHERE game_id=?3 AND job_id=?4
            AND plan_sha256=?5 AND folder=?6 AND (body_id=?1 OR migrated_body_id=?1 OR
            (body_id IS NULL AND migrated_body_id IS NULL AND integrity_sha256 IS NULL))";
        let args = params![self.from, self.to, self.row.game_id, self.row.job_id, self.row.plan_sha256, self.row.folder];
        let count = db.execute(sql, args).map_err(io::Error::other)?;
        if count != 1 {
            return Err(conflict());
        }
        Ok(())
    }
}
