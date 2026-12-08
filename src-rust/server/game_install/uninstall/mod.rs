//! 游戏本体先隔离，后清空，最后解除登记。
//! 每道磁盘屏障都支持同一游戏、同一任务的显式重试。

mod disk;
mod journal;
mod ownership;
mod relocation;
#[cfg(test)]
mod tests;
pub(super) use disk::Volume;
pub(crate) use ownership::{LegacySite, body_id};
pub(crate) use relocation::Rebind;

use super::registry::Installed;
use crate::server::metadata;
use crate::server::{
    database::{self, Database},
    filesystem::{UserDirs, clear_directory},
};
use disk::{Site, identity};
use journal::{Intent, Store};
use ownership::{Owner, Tag, binding_device, require_tag};
use rusqlite::Connection;
use std::fs::File;
use std::{io, path::Path};

pub(in crate::server::game_install) const VOLUME: &str = "dataRecovery.reason.gameVolume";
pub(in crate::server::game_install) const DIRECTORY: &str = "dataRecovery.reason.gameDirectory";
pub(in crate::server::game_install) const RECEIPT: &str = "dataRecovery.reason.gameReceipt";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct EvidenceIssue(&'static str, #[source] Option<io::Error>);

pub(in crate::server::game_install) fn evidence(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, EvidenceIssue(reason, None))
}

pub(in crate::server::game_install) fn evidence_error(reason: &'static str) -> impl Fn(io::Error) -> io::Error {
    move |error| io::Error::new(error.kind(), EvidenceIssue(reason, Some(error)))
}

pub(in crate::server::game_install) fn is_evidence_error(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause| cause.is::<EvidenceIssue>())
}

// 固定所有原件的描述符，不以收据内的路径定位对象。
pub(in crate::server::game_install) struct RecoverySite<'a> {
    site: Site<'a>,
    receipt: File,
    body: File,
}

impl<'a> RecoverySite<'a> {
    pub fn open(data: &Path, row: &'a Installed) -> io::Result<Self> {
        let site = Site::locate(data, row).map_err(evidence_error(DIRECTORY))?;
        let receipt = site.receipt().map_err(evidence_error(RECEIPT))?;
        let body = site.source().map_err(evidence_error(DIRECTORY))?;
        Ok(Self { site, receipt, body })
    }

    pub fn root(&self) -> &File {
        &self.site.root
    }

    pub fn binding(&self) -> io::Result<Tag> {
        require_tag(self.root(), &self.body)
    }

    pub fn marker(&self) -> io::Result<[u64; 4]> {
        metadata::installs::disk_identity(&self.receipt).map_err(evidence_error(RECEIPT))
    }

    // 先认证卷和目录，再从同一数据库快照取得登记；迁移副本保持单独标记。
    pub fn registered<'s>(&'s self, (data, db): (&'s Path, &Connection)) -> io::Result<(Volume<'s>, Tag, bool)> {
        let volume = Volume::open(data, &self.site.data)?;
        let live = self.binding()?;
        let owner = Owner::load(db, self.site.row)?;
        let (_, copy) = owner.check(&self.site, (&self.body, &self.receipt), (&volume, live))?;
        Ok((volume, live, copy))
    }

    pub fn verify(&self, data: &Path, expected: (&Tag, [u64; 4])) -> io::Result<u64> {
        let volume = Volume::open(data, &self.site.data)?;
        let saved = binding_device(&self.binding()?, expected.0).ok_or_else(|| evidence(DIRECTORY))?;
        volume.require(saved)?;
        // 设备号可重排，但原本体和原收据必须沿用同一份已登记的旧设备号。
        let marker = self.marker()?;
        if expected.1[0] != saved || marker[1..] != expected.1[1..] {
            return Err(evidence(RECEIPT));
        }
        Ok(saved)
    }
}

pub(crate) fn registered_recovery_root(data: &Path, db: &Connection, row: &Installed) -> io::Result<File> {
    verified_repair_body(data, db, row).map(|(root, _, _)| root)
}

pub(crate) fn verified_repair_body(data: &Path, db: &Connection, row: &Installed) -> io::Result<(File, File, File)> {
    let site = RecoverySite::open(data, row)?;
    site.registered((data, db))?;
    Ok((site.site.root, site.body, site.receipt))
}

// 这里取现场见证而非卸载授权；没有登记佐证也不应丢掉原始诊断。
pub(in crate::server::game_install) fn recovery_binding(data: &Path, row: &Installed) -> io::Result<(File, Tag, [u64; 4])> {
    let site = RecoverySite::open(data, row)?;
    let binding = site.binding()?;
    let marker = site.marker()?;
    Ok((site.site.root, binding, marker))
}

// 正在卸载并非缺失登记；让原卸载流程继续，但只在已有意图和磁盘现场吻合时才延期。
pub(in crate::server::game_install) fn pending_recovery(data: &Path, db: &rusqlite::Connection, row: &Installed) -> io::Result<bool> {
    let Some(mut intent) = journal::current(db, row)? else {
        return Ok(false);
    };
    let site = Site::locate(data, row)?;
    let volume = Volume::open(data, &site.data)?;
    volume.rebase(&mut intent)?;
    site.attached(&intent)?;
    // 隔离名只能由持久化令牌导出；不能通过扫描发现候选卸载对象。
    let hidden = format!(".ssmt4-remove-{}", intent.token);
    let verified = match intent.phase.as_str() {
        "prepared" => prepared_tree(&site, &intent, &hidden)?,
        "detached" => site.moved(&intent, &hidden)?.is_some(),
        "empty" => {
            // empty 屏障已经提交；隔离名消失允许继续，但出现替代物仍报错。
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

fn reserve(store: &mut Store<'_>, site: &Site<'_>, (data, volume): (&Path, &Volume<'_>)) -> io::Result<Intent> {
    let receipt = site.receipt()?;
    let body = site.source()?;
    let db = store.db.connection().map_err(io::Error::other)?;
    Owner::load(db, store.row)?.check(site, (&body, &receipt), (volume, require_tag(&site.root, &body)?))?;
    // 未持久化的请求只能观察；不能先改名或因入口文件损坏而放弃检查真实所有权。
    store.begin(data, (identity(&site.root)?, identity(&receipt)?, identity(&body)?))
}

fn resume(store: &mut Store<'_>, site: &Site<'_>, mut i: Intent) -> io::Result<()> {
    let hidden = format!(".ssmt4-remove-{}", i.token);
    // 每次变更磁盘前都使用原意图里的身份，不重新认领同名文件。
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
    let volume = Volume::open(data, &site.data)?;
    let mut intent = match saved {
        Some(intent) => intent,
        None => reserve(&mut store, &site, (data, &volume))?,
    };
    volume.rebase(&mut intent)?;
    resume(&mut store, &site, intent)
}

pub(crate) fn remove_installation(record: &Installed) -> io::Result<()> {
    let _layout = crate::server::filesystem::locations::writer_session()?;
    let dirs = UserDirs::current()?;
    let root = dirs.open_data_dir()?;
    // 数据库和活动根只由宿主确定；渲染器没有路径或“强制取消登记”入口。
    run(record, (&dirs.data_dir(), root), &mut database::for_user()?)
}
