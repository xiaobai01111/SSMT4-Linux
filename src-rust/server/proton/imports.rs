//! 导入记录只保存现有目录的路径，删除登记无需也不应操作该目录中的文件。

use super::{Kind, database, library::Library};
use crate::server::{
    database::first_column,
    metadata::personal::{self, RowChange},
};
use rusqlite::{Connection, TransactionBehavior};
use std::{
    io,
    path::{Path, PathBuf},
};

fn path_text(path: &Path) -> io::Result<&str> {
    // Electron 文件选择器和界面的 JSON 路径都使用 Unicode。
    path.to_str().ok_or_else(|| io::Error::other("Proton 路径无法用 UTF-8 表示"))
}

fn write_path(path: &Path, statement: &str) -> io::Result<usize> {
    let path = path_text(path)?;
    let mut db = database()?;
    // 持有活动库的写锁再比较登记，其他窗口不能插到恢复凭据的前后值之间。
    let connection = db.connection().map_err(io::Error::other)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(io::Error::other)?;
    let (rows, receipt) = personal::change(&tx, RowChange::Proton(path), || {
        let rows = tx.execute(statement, [path]).map_err(io::Error::other)?;
        Ok(rows)
    })?;
    // 事务回滚不会推进可信代次；提交后的保护失败由凭据回执报告。
    let committed = tx.commit();
    committed.map_err(io::Error::other)?;
    receipt.finish()?;
    Ok(rows)
}

pub(super) fn record(path: &Path) -> io::Result<bool> {
    // 主键处理多个窗口选择同一安装目录的竞争，返回实际新增的条目数。
    let statement = "INSERT INTO proton_imports(path) VALUES (?1) ON CONFLICT(path) DO NOTHING";
    Ok(write_path(path, statement)? == 1)
}

pub(super) fn forget_in_library(kind: Kind, path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "只能从登记中忘记绝对路径"));
    }
    // 只借用发布根锁。忘记离线工具不需要重放安装或读取工具目录。
    let (_library, _data, _root) = Library::lock_published(kind)?;
    // 路径可能已卸载或被重新挂载；这里只按登记键删除数据库记录。
    write_path(path, "DELETE FROM proton_imports WHERE path=?1")?;
    Ok(())
}

pub(super) fn paths() -> io::Result<Vec<PathBuf>> {
    let config =
        crate::server::filesystem::locations::read_config_root()?.ok_or_else(|| io::Error::other("业务数据库缺失，禁止自动重建"))?;
    let db = crate::server::database::Database::open_read_only_in(&config).map_err(io::Error::other)?;
    registered_paths(db.read_connection().map_err(io::Error::other)?)
}

fn registered_paths(connection: &Connection) -> io::Result<Vec<PathBuf>> {
    // 查询只读登记键，目录在下一步合并本地列表时才检查；一块离线盘不妨碍读取其余记录。
    let mut query = connection.prepare("SELECT path FROM proton_imports ORDER BY path").map_err(io::Error::other)?;
    let rows = query.query_map([], first_column::<String>).map_err(io::Error::other)?;
    rows.map(|row| row.map(PathBuf::from)).collect::<rusqlite::Result<_>>().map_err(io::Error::other)
}
