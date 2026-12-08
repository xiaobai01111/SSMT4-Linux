//! 游戏本体先隔离，后清空，最后解除登记。
//! 每道磁盘屏障都支持同一游戏、同一任务的显式重试。

mod disk;
mod journal;
mod ownership;
mod relocation;
#[cfg(test)]
mod tests;
pub(crate) use ownership::{body_id, legacy_index, migration_body};
pub(crate) use relocation::Rebind;

use super::registry::Installed;
use crate::server::metadata;
use crate::server::{
    database::{self, Database},
    filesystem::{UserDirs, clear_directory},
};
use disk::{Site, identity};
use journal::{Intent, Store};
use std::fs::File;
use std::{io, path::Path};

// 业务登记不足以证明所有权。原发布容器、任务收据与游戏树必须仍在同一组现场位置。
pub(crate) fn recovery_binding(data: &Path, row: &Installed) -> io::Result<(File, [u8; 64], [u64; 4])> {
    let site = Site::locate(data, row).map_err(|e| io::Error::new(e.kind(), "游戏任务根不可用，未重新登记"))?;
    let receipt = site.receipt().map_err(|e| io::Error::new(e.kind(), "原发布收据或容器不可核验，未重新登记"))?;
    let body = site.source().map_err(|e| io::Error::new(e.kind(), "游戏本体不可用，未重新登记"))?;
    let proof = body_id(&site.root, &body)?.ok_or_else(conflict)?;
    Ok((site.root, proof, metadata::installs::disk_identity(&receipt)?))
}

// 正在卸载并非缺失登记；让原卸载流程继续，但只在已有意图和磁盘现场吻合时才延期。
pub(in crate::server::game_install) fn pending_recovery(data: &Path, db: &rusqlite::Connection, row: &Installed) -> io::Result<bool> {
    let Some(intent) = journal::current(db, row)? else {
        return Ok(false);
    };
    let site = Site::locate(data, row)?;
    site.attached(&intent)?;
    let hidden = format!(".ssmt4-remove-{}", intent.token);
    let verified = match intent.phase.as_str() {
        "prepared" => prepared_tree(&site, &intent, &hidden)?,
        "detached" => site.moved(&intent, &hidden)?.is_some(),
        "empty" => {
            site.moved(&intent, &hidden)?;
            true
        }
        _ => false,
    };
    if !verified {
        return Err(conflict());
    }
    Ok(true)
}

fn prepared_tree(site: &Site<'_>, intent: &Intent, hidden: &str) -> io::Result<bool> {
    // 数据库可能先于改名或晚于改名被读取，两种现场均须核对原树身份。
    match site.source() {
        Ok(body) => Ok(identity(&body)? == intent.body && disk::vacant(&site.root, hidden).is_ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(site.moved(intent, hidden)?.is_some()),
        Err(e) => Err(e),
    }
}

fn conflict() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "游戏卸载的安装目录、收据或隔离凭据不符；已保留登记，请核对原目录")
}

fn reserve(store: &mut Store<'_>, site: &Site<'_>, data: &Path) -> io::Result<Intent> {
    let receipt = site.receipt()?;
    let body = site.source()?;
    let db = store.db.connection().map_err(io::Error::other)?;
    ownership::Owner::load(db, store.row)?.check(site, &body)?;
    // 未持久化的请求只能观察；不能先改名或因入口文件损坏而放弃检查真实所有权。
    store.begin(data, (identity(&site.root)?, identity(&receipt)?, identity(&body)?))
}

fn resume(store: &mut Store<'_>, site: &Site<'_>, mut i: Intent) -> io::Result<()> {
    let hidden = format!(".ssmt4-remove-{}", i.token);
    if i.phase == "prepared" {
        site.isolate(&i, &hidden)?;
        store.advance(&mut i, "detached")?;
    }
    if i.phase == "detached" {
        let body = site.moved(&i, &hidden)?.ok_or_else(conflict)?;
        clear_directory(&body)?;
        // 空目录已同步但在提交 empty 之前仍持有它；
        // 断电后不能将不明的消失当作成功。
        store.advance(&mut i, "empty")?;
    }
    if i.phase != "empty" {
        return Err(conflict());
    }
    site.release(&i, &hidden)?;
    // 只有隔离区已安全释放，才能清除规则和数据库登记；缺失的主体不是完成证明。
    super::rules::forget(&site.root)?;
    store.finish(&i)
}

fn run(record: &Installed, (data, root): (&Path, File), db: &mut Database) -> io::Result<()> {
    let mut store = Store { db, row: record };
    // 旧窗口传入的快照可能过期。首先在同一配置库匹配完整登记，再接触游戏目录。
    let saved = store.load()?;
    let site = Site::locate_in(root, record)?;
    let intent = match saved {
        Some(intent) => intent,
        None => reserve(&mut store, &site, data)?,
    };
    resume(&mut store, &site, intent)
}

pub(crate) fn remove_installation(record: &Installed) -> io::Result<()> {
    let _layout = crate::server::filesystem::locations::writer_session()?;
    let dirs = UserDirs::current()?;
    let root = dirs.open_data_dir()?;
    // 数据库和活动根只由宿主确定；渲染器没有路径或“强制取消登记”入口。
    run(record, (&dirs.data_dir(), root), &mut database::for_user()?)
}
