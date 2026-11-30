//! 类别锁内冻结名称。普通发布先核实真实任务；
//! 重建和旧树迁入不补写任何成功历史。

use super::{
    EMPTY_FAMILY, EMPTY_VERSION, Kind, NO_SOURCE, Row,
    allocation::Site,
    conflict,
    journal::{self, Journal},
    lookup, recovery, registered,
    transition::install,
};
use crate::server::proton::{
    catalog, database, jobs, layout,
    library::{Library, Receipt},
};
use std::io;

// 借用收据中的原始名称，只有持久行本身才分配展示名及路径。
struct Display<'a> {
    family: &'a str,
    version: &'a str,
    source: Option<String>,
    defaults: u8,
}

impl<'a> Display<'a> {
    fn new(kind: Kind, r: &'a Receipt) -> Self {
        let mut defaults = 0;
        let mut family = r.family.as_str();
        let mut version = r.version.as_str();
        if family.is_empty() {
            family = "其他本地版本";
            defaults |= EMPTY_FAMILY;
        }
        if version.is_empty() {
            version = &r.id;
            defaults |= EMPTY_VERSION;
        }
        // 来源推断只读已有离线清单；
        // 展示字段的推断不会改变原始收据的所有权条件。
        let source = r.family_id.clone().or_else(|| {
            defaults |= NO_SOURCE;
            catalog::family_id(kind, &r.id)
        });
        Self { family, version, source, defaults }
    }

    fn row(self, r: &Receipt, dirs: (String, String), (package, state): (&str, &str)) -> Row {
        Row {
            id: r.id.clone(),
            install_job: r.install_job,
            family_id: self.source,
            arch: r.arch.clone(),
            family_name: self.family.into(),
            version: self.version.into(),
            family_dir: dirs.0,
            version_dir: dirs.1,
            package_type: package.into(),
            receipt_defaults: self.defaults,
            state: state.into(),
            object_id: None,
            staging_id: None,
            detached: false,
            remove_token: None,
        }
    }
}

pub(super) fn recovered_row(receipt: &Receipt, source: Option<String>, (family, version, package): (&str, &str, &str)) -> Row {
    let mut defaults = 0;
    if receipt.family.is_empty() {
        defaults |= EMPTY_FAMILY;
    }
    if receipt.version.is_empty() {
        defaults |= EMPTY_VERSION;
    }
    if receipt.family_id.is_none() {
        defaults |= NO_SOURCE;
    }
    Display {
        family: if receipt.family.is_empty() { "其他本地版本" } else { &receipt.family },
        version: if receipt.version.is_empty() { &receipt.id } else { &receipt.version },
        source,
        defaults,
    }
    .row(receipt, (family.into(), version.into()), (package, "installed"))
}

fn occupied(id: &str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, format!("版本已有安装或待处理登记：{id}"))
}

fn authorize(kind: Kind, r: &Receipt, package: &str) -> io::Result<()> {
    if package != "binary" {
        return Err(conflict());
    }
    jobs::require_publication(kind, &r.id, r.install_job.ok_or_else(conflict)?)
}

// 类别只有一个操作槽。
// 失败的迁移或卸载不能让同类另一项请求抹掉原凭据。
fn retry(prior: Row, receipt: &Receipt, fresh: bool) -> io::Result<Row> {
    if fresh && prior.state == "publishing" && prior.matches(receipt) {
        return Ok(prior);
    }
    Err(occupied(&prior.id))
}

/// reserve 只交付已持久化的冻结名，
/// 不在业务库内提前创建安装或占用历史号。
pub(in crate::server::proton) fn reserve(
    library: &Library,
    receipt: &Receipt,
    (package, object): (&str, Option<[u8; 16]>),
) -> io::Result<Row> {
    if !catalog::valid_id(&receipt.id) {
        return Err(conflict());
    }
    let kind = library.kind;
    // 迁移携带已经核对过的树身份；普通发布必须在冻结新名字前验证源任务。
    if object.is_none() {
        authorize(kind, receipt, package)?;
    }
    let journal = Journal::for_write(kind)?;
    let mut db = database()?;
    let conn = db.connection().map_err(io::Error::other)?;
    // 读取旧意图优先于分配新名，同一请求中断后才能恢复冻结位置。
    if let Some(prior) = journal.load()? {
        registered(conn, kind, &prior).map_err(io::Error::other)?;
        return retry(prior, receipt, object.is_none());
    }
    if lookup(conn, kind, &receipt.id).map_err(io::Error::other)?.is_some() {
        return Err(occupied(&receipt.id));
    }
    let display = Display::new(kind, receipt);
    let site = Site { db: conn, kind };
    // 若来自已改名的同一来源，分配器会返回原家族目录，
    // 而不是按当前名称另建家族。
    let family_dir = site.family(display.family, display.source.as_deref())?;
    let family = layout::ensure(&library.published_root, &family_dir)?;
    let version_dir = site.version((&family, &family_dir), (display.version, &receipt.id))?;
    let state = if object.is_some() { "migrating" } else { "publishing" };
    let mut row = display.row(receipt, (family_dir, version_dir), (package, state));
    row.object_id = object;
    // 限定名也可能已有一条负载丢失的持久登记，不能只靠磁盘上的空位判断。
    if !row.matches(receipt) || registered(conn, kind, &row).map_err(io::Error::other)? {
        return Err(conflict());
    }
    // 目录打开期间可能被换名；写出意图前最后核对它仍挂在原根。
    library.roots_attached()?;
    journal.save(None, &row)?;
    Ok(row)
}

/// 调用者持类别锁并已重验实际树、收据和冻结目录。
/// 接管不重新分配名字，也不依赖缓存仍在。
pub(in crate::server::proton) fn adopt(kind: Kind, receipt: &Receipt, (family, version, package): (&str, &str, &str)) -> io::Result<()> {
    let row = Display::new(kind, receipt).row(receipt, (family.into(), version.into()), (package, "installed"));
    if !row.valid() || !row.matches(receipt) {
        return Err(conflict());
    }
    // 同一安装的未结工作只能由原发布者或移除者推进，扫描收据不构成推进权限。
    if let Some(prior) = journal::current(kind)?
        && prior.overlaps(&row)
    {
        return Err(occupied(&prior.id));
    }
    let mut db = database()?;
    let change = db
        .write_transaction(|tx| {
            let change = recovery::prepare_install(tx, kind, &row)?;
            install(tx, kind, &row)?;
            Ok(change)
        })
        .map_err(io::Error::other)?;
    recovery::finish_install(&db, change, (kind, &row.id))
}
