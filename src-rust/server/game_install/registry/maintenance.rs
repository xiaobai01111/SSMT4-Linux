//! 维护操作使用登记时的原始收据。
//! 公共终态是单向屏障，不因缓存中仍有发布日志而失效。

use super::Installed;
use crate::server::{
    config, database,
    game_install::{deploy, layout::RECEIPT},
};
use rusqlite::{Connection, OpenFlags, params};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

// 同时匹配游戏和原任务号，重装后的任务不能借用上一次完成记录。
pub(crate) fn was_completed(job_id: i64, game_id: &str) -> io::Result<bool> {
    let mut database = database::for_user()?;
    let db = database.connection().map_err(io::Error::other)?;
    installation_completed(db, job_id, game_id)
}

pub(in crate::server::game_install) fn installation_completed(db: &Connection, job_id: i64, game_id: &str) -> io::Result<bool> {
    let sql = "SELECT EXISTS(SELECT 1 FROM install_history WHERE kind='game' AND phase='complete' AND job_id=?1 AND release_id=?2)
        OR EXISTS(SELECT 1 FROM game_installation_proofs p JOIN game_installations i USING(job_id)
                  WHERE p.job_id=?1 AND i.game_id=?2)";
    db.query_row(sql, params![job_id, game_id], crate::server::database::first_column).map_err(io::Error::other)
}

// O_PATH 不打开设备或 FIFO；绑定挂载、软硬链接、其他用户可写的文件都不能授权操作。
pub(crate) fn verified_receipt(parent: &File, record: &Installed) -> io::Result<File> {
    let mut file = deploy::regular(parent, Path::new(RECEIPT))?;
    if file.metadata()?.mode() & 0o022 != 0 {
        return Err(io::Error::other("游戏安装收据不能允许其他用户写入"));
    }
    // 只按可信登记序列化，不按磁盘提供的长度分配；任何尾随字节也算收据不同。
    let expected = serde_json::to_vec(record)?;
    let mut buffer = [0u8; 1024];
    for part in expected.chunks(buffer.len()) {
        let bytes = &mut buffer[..part.len()];
        file.read_exact(bytes)?;
        if bytes != part {
            return Err(io::Error::other("磁盘收据与游戏安装登记不符"));
        }
    }
    if file.read(&mut buffer[..1])? != 0 {
        return Err(io::Error::other("游戏安装收据含多余字节"));
    }
    Ok(file)
}

// 迁移在布局锁内运行，不能通过当前活动布局再次打开配置。旧库也不能因检查而升级。
pub(crate) fn check_removal_relocation(config_dir: &Path) -> io::Result<()> {
    let path = config_dir.join(config::DATABASE_FILE);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if !meta.is_file() => return Err(io::Error::other("配置数据库不是普通文件")),
        meta => {
            meta?;
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = Connection::open_with_flags(path, flags).map_err(io::Error::other)?;
    movable(&db)
}

fn movable(db: &Connection) -> io::Result<()> {
    // 仅空库可跳过；首发 V1 已记录卸载中断，不能凭旧版本门槛放行搬迁。
    if !database::initialized_table(db, "game_removals").map_err(io::Error::other)? {
        return Ok(());
    }
    let pending: bool =
        db.query_row("SELECT EXISTS(SELECT 1 FROM game_removals)", [], crate::server::database::first_column).map_err(io::Error::other)?;
    if pending {
        return Err(io::Error::other("请先在游戏设置中完成中断的卸载，再迁移安装目录"));
    }
    Ok(())
}
