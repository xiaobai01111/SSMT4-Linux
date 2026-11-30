//! 成功介质的持久归属只依赖任务头、逐件身份和业务终态，不回查过程日志。
//! 盘点和删除共用路径与文件身份规则，只有删除持独占租约。

mod capture;
mod leaf;

use super::{Game, Inventory, Record, Usage, invalid, object_identity, settlement, task_cache};
use crate::server::{cache_management::Observation, game_install::task_record};
use rusqlite::{Connection, OptionalExtension, Statement, params};
use std::{
    fs::File,
    io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(in crate::server::game_install::service) use capture::snapshot;

// 批量游标与单点查询共用字段顺序，交给同一行解码器。
macro_rules! receipt_query {
    ($filter:literal) => {
        concat!(
            "SELECT path,member_id,base_identity,parent_identity,device,inode,byte_length,
            modified_seconds,modified_nanos,setup_sha256 FROM game_media_receipts WHERE job_id=?1",
            $filter
        )
    };
}

pub(super) struct ReceiptSet {
    // 已卸载的安装不再有登记行，仍沿用原基线与成功历史。
    integrity: Option<String>,
    ended: SystemTime,
    // 该 inode 只在向导曾获执行权且仍有可认证基线时保留。
    wizard: Option<[u8; 16]>,
}

impl ReceiptSet {
    pub(super) fn load(db: &Connection, record: &Record) -> io::Result<Option<Self>> {
        // 以编号命中但身份不符是冲突，不能降级到旧日志路径。
        let sql = "SELECT task_identity=?2 AND plan_sha256=?3,integrity_sha256,
            ended_seconds,ended_nanos,wizard_lock FROM game_media_snapshots WHERE job_id=?1";
        type Fields = (bool, Option<String>, i64, i32, Option<[u8; 16]>);
        let row: Option<Fields> = db
            .query_row(sql, params![record.id, &record.directory[..], record.sha()?], |row| row.try_into())
            .optional()
            .map_err(io::Error::other)?;
        let Some((matches, integrity, seconds, nanos, wizard)) = row else {
            return Ok(None);
        };
        if !matches || (integrity.is_some() && wizard.is_some() != record.attempt.is_some()) {
            return Err(invalid());
        }
        Ok(Some(Self { integrity, ended: clock(seconds, nanos)?, wizard }))
    }

    pub(super) fn collect(&self, game: &Game, out: &mut Inventory) -> io::Result<()> {
        // 借用读连接时就地追加原容量容器，不另建一份可能含数万分块的快照。
        let mut entries = std::mem::take(&mut out.entries);
        let result = self.collect_leaves(game, (out, &mut entries));
        out.entries = entries;
        result
    }

    fn collect_leaves(&self, game: &Game, (out, entries): (&Inventory, &mut Vec<Observation>)) -> io::Result<()> {
        let db = out.database().ok_or_else(|| out.database_error())?;
        // 扫描不获取独占锁，只核对锁的原身份；执行阶段才争其租约。
        if let Some(lock) = self.observe_wizard(game)? {
            entries.push(lock);
        }
        let usage = self.usage(game, db)?;
        self.visit(db, game.record.id, |leaf| {
            if let Some(found) = leaf.observe(game, usage)? {
                entries.push(found);
            }
            Ok(())
        })?;
        // 空槽单独计为目录，不把已退役的请求与断点记录重新纳入媒体账本。
        super::transfer_slots::collect(game, (db, entries), usage)
    }

    pub(super) fn prove(&self, game: &Game, db: &Connection) -> io::Result<Usage> {
        // 有基线并不代表结算成功，待恢复任务的介质仍属于业务。
        let usage = self.usage(game, db)?;
        if !matches!(usage, Usage::Released(_)) {
            return Err(invalid());
        }
        // 即使坏掉的行不在本轮选择内，整组也不能继续授予释放权。
        self.visit(db, game.record.id, |leaf| leaf.verify(game))?;
        Ok(usage)
    }

    pub(super) fn point(db: &Connection) -> io::Result<Statement<'_>> {
        // 联合主键只命中一条，整个读事务共用这一条已编译语句。
        let point = db.prepare(receipt_query!(" AND path=?2"));
        point.map_err(io::Error::other)
    }

    pub(super) fn pin_leaf(
        &self,
        game: &Game,
        query: &mut Statement<'_>,
        (path, usage): (&Path, Usage),
    ) -> io::Result<Option<(Observation, File, File)>> {
        // 只认选中路径，不以相同身份的另一条回执补发证明。
        let bound = params![game.record.id, path.to_str().ok_or_else(invalid)?];
        let mut rows = query.query(bound).map_err(io::Error::other)?;
        let row = rows.next().map_err(io::Error::other)?.ok_or_else(invalid)?;
        self.leaf(row)?.pin_observation(game, usage)
    }

    fn visit(&self, db: &Connection, id: i64, mut visit: impl FnMut(leaf::Leaf<'_>) -> io::Result<()>) -> io::Result<()> {
        let mut query = db.prepare(receipt_query!("")).map_err(io::Error::other)?;
        let mut rows = query.query([id]).map_err(io::Error::other)?;
        // 游标每次只借一条记录，缺叶继续盘点同组仍在磁盘的其他分卷。
        while let Some(row) = rows.next().map_err(io::Error::other)? {
            visit(self.leaf(row)?)?;
        }
        Ok(())
    }

    fn leaf<'a>(&self, row: &'a rusqlite::Row<'_>) -> io::Result<leaf::Leaf<'a>> {
        // 无独立发布摘要的旧记录只允许空回执，不能认领任意同名文件。
        if self.integrity.is_none() {
            return Err(invalid());
        }
        leaf::Leaf::from_row(row).map_err(io::Error::other)
    }

    fn observe_wizard(&self, game: &Game) -> io::Result<Option<Observation>> {
        let Some(lock) = self.named_wizard(game)? else {
            return Ok(None);
        };
        let path = game.path.join("installer.lock");
        // 此文件在持久介质之外：只计量，不能进入选择或自动回收。
        game.observation((path, &lock), ("journal", Usage::InUse)).map(Some)
    }

    pub(super) fn named_wizard(&self, game: &Game) -> io::Result<Option<File>> {
        // 未执行过向导的任务没有执行租约；有记载时才按原名校验。
        if self.wizard.is_none() {
            return Ok(None);
        }
        let lock = task_cache::open_record(&game.directory, "installer.lock".as_ref())?;
        self.check_lease(lock.as_ref())?;
        Ok(lock)
    }

    pub(super) fn usage(&self, game: &Game, db: &Connection) -> io::Result<Usage> {
        let record = &game.record;
        if !settlement::complete(db, record, self.integrity.as_deref())? {
            return Ok(Usage::RecoveryRequired);
        }
        // 新任务预写证明后可能中断很久；终态头较晚时从真实结算开始算保留期。
        let end = match task_record::updated_at(db, record.id, &game.directory)? {
            Some(time) => time.max(self.ended),
            None => self.ended,
        };
        Ok(Usage::Released(Some(end)))
    }

    pub(super) fn check_lease(&self, lock: Option<&File>) -> io::Result<()> {
        // 同名替换的锁无法约束持旧句柄的向导；必须持有最初登记的实际文件。
        if let Some(expected) = self.wizard
            && lock.map(object_identity).transpose()? != Some(expected)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn clock(seconds: i64, nanos: i32) -> io::Result<SystemTime> {
    // 时间拆两列以保留旧日志 mtime 的精度，不使用迁移发生的时刻。
    let offset = Duration::new(seconds.unsigned_abs(), nanos.unsigned_abs());
    if seconds < 0 || nanos < 0 { UNIX_EPOCH.checked_sub(offset) } else { UNIX_EPOCH.checked_add(offset) }.ok_or_else(invalid)
}
