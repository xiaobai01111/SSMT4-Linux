//! 只在类别锁内推进一次发布；改名后因 I/O 或事务中断的结果不能交给通用失败结算。

use crate::server::{
    filesystem::descriptor,
    proton::{
        archive,
        kind::Kind,
        layout,
        library::{Library, Published, Receipt, read_receipt},
        registry::{self, Row},
        stage::Stage,
    },
};
use rustix::fs::{RenameFlags, renameat_with};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

// 仅 worker 识别这个重试信号；包装原始错误而非丢弃 fsync、权限或 SQLite 的具体原因。
fn pending(error: io::Error) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, error)
}

fn conflict(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, reason.into())
}

fn unsafe_entry(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotADirectory || error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
}

// ENOENT 与链接或普通文件必须分开；其余读错误不能断言已经占用或确实不存在。
fn existing(parent: &File, name: &str) -> io::Result<Option<File>> {
    match layout::open_dir(parent, name) {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if unsafe_entry(&e) => Err(conflict(format!("同名位置不是受管目录：{name}（{e}）"))),
        Err(e) => Err(pending(e)),
    }
}

/// 缺少或伪造收据是确定的归属冲突，不因重试就允许另一个包替换它。
fn owned(kind: Kind, directory: &File, row: &Row) -> io::Result<Receipt> {
    let receipt = read_receipt(kind, directory).map_err(receipt_error)?;
    if !row.matches(&receipt) {
        return Err(conflict("同名版本的收据与安装登记不一致"));
    }
    Ok(receipt)
}

fn receipt_error(error: io::Error) -> io::Error {
    // 普通文件损坏或 TOML 不合法与磁盘暂时不可读是两种不同的恢复结论。
    if error.kind() == io::ErrorKind::NotFound || error.raw_os_error().is_none() || unsafe_entry(&error) {
        return conflict(format!("同名版本没有有效的本类收据：{error}"));
    }
    pending(error)
}

fn destination(library: &Library, row: &Row) -> io::Result<Option<(File, File)>> {
    // 只将 ENOENT 投影为空；不能把无权限、链接或族目录改名等同于没有安装。
    let Some(family) = existing(&library.published_root, &row.family_dir)? else {
        return Ok(None);
    };
    let tree = existing(&family, &row.version_dir)?;
    Ok(tree.map(|tree| (family, tree)))
}

// 确认固定家族仍能经活动根访问。私有父级或目标被交换都不能仅凭旧句柄签发成功。
fn finish(library: &Library, row: &Row, expected: &File) -> io::Result<()> {
    library.roots_attached().map_err(pending)?;
    let (family, version) = destination(library, row)?.ok_or_else(|| conflict("改名后家族或版本目录已消失"))?;
    if layout::identity(&version).map_err(pending)? != layout::identity(expected).map_err(pending)? {
        return Err(conflict("改名后同名版本已被另一目录替代"));
    }
    owned(library.kind, &version, row)?;
    family.sync_all().map_err(pending)?;
    registry::complete(library.kind, row).map_err(pending)
}

/// 未结事务和业务库重建都可能留下已有目标。
/// 只认同一任务、同一登记和本类收据。
pub(in crate::server::proton) fn reconcile(library: &Library, id: &str, job: i64) -> io::Result<bool> {
    let Some(row) = registry::get_by_id(library.kind, id).map_err(pending)? else {
        return Ok(false);
    };
    if row.install_job != Some(job) {
        return Err(conflict(format!("同名 {} 版本已有安装登记", library.kind.label())));
    }
    match row.state.as_str() {
        "publishing" | "installed" => recover_target(library, &row),
        _ => Err(conflict("同名版本已安装或正在卸载")),
    }
}

/// 仅由成功或取消历史的终态重放调用。
/// 此时不再取类别锁，避免反向等待发布方。
pub(super) fn cleanup(job: &super::Job) -> io::Result<()> {
    job.clean_published()
}

fn recover_target(library: &Library, row: &Row) -> io::Result<bool> {
    let Some((_, tree)) = destination(library, row)? else {
        if row.state == "installed" {
            return Err(conflict("登记的已安装版本已丢失"));
        }
        return Ok(false);
    };
    // 即使旧缓存暂时不可读，外物占据目标也应立即报冲突；同步后还要核实名称未被交换。
    let receipt = owned(library.kind, &tree, row)?;
    // 历史收据上的数字可能与重建后的新任务重复，只有真实处于发布阶段的日志可结算。
    let id = row.install_job.ok_or_else(|| conflict("发布的安装登记缺少任务号"))?;
    let mut store = super::Store::for_user().map_err(pending)?;
    let job = store.publishing(library.kind, &row.id, id).map_err(pending)?.ok_or_else(|| conflict("安装收据不属于正在发布的任务"))?;
    verify_frozen(&job, &receipt)?;
    job.sync_prior().map_err(pending)?;
    finish(library, row, &tree)?;
    Ok(true)
}

fn verify_frozen(job: &super::Job, receipt: &Receipt) -> io::Result<()> {
    let release = job.release.as_ref().ok_or_else(|| conflict("发布任务没有冻结的附件信息"))?;
    let info = &release.info;
    // 同一个来源或版本名并不能证明安装的是这个附件；可选字段也要区分缺失与具体值。
    let arch = (!info.arch.is_empty()).then_some(info.arch.as_str());
    let matches = info.id == receipt.id
        && info.version == receipt.version
        && info.source == receipt.family
        && info.family_id == receipt.family_id
        && arch == receipt.arch.as_deref()
        && receipt.install_job == Some(job.id);
    if !matches {
        return Err(conflict("安装收据与任务冻结的附件信息不符"));
    }
    Ok(())
}

fn leaf(path: &Path) -> io::Result<&OsStr> {
    path.file_name().ok_or_else(|| io::Error::other("解包目录缺少名称"))
}

/// 冻结的名称可能源自早前的来源显示名；
/// 签发时直接取预留结果，不解码磁盘名字。
#[derive(serde::Serialize)]
struct Signed<'a> {
    #[serde(flatten)]
    receipt: &'a Receipt,
    published: Published<&'a str>,
}

// 平铺包直接借用已有的暂存目录句柄；
// 只有确实存在包装层时才打开一个额外子目录。
fn wrapper(kind: Kind, stage: &Stage<'_>) -> io::Result<Option<(PathBuf, File)>> {
    stage.attached()?;
    let root = descriptor(&stage.directory);
    let folder = archive::payload_root(kind, &root)?;
    if folder == root {
        return Ok(None);
    }
    if folder.parent() != Some(root.as_path()) {
        return Err(io::Error::other("安装包根不在解包目录内"));
    }
    let directory = layout::local_dir(&stage.directory, leaf(&folder)?)?;
    Ok(Some((folder, directory)))
}

fn sign(kind: Kind, tree: &File, receipt: Signed<'_>) -> io::Result<()> {
    // 独占创建拒绝包内预置的收据和链接，目录同步让标记与已验证的树一同落地。
    let mut marker = File::create_new(descriptor(tree).join(kind.marker()))?;
    marker.write_all(toml::to_string(&receipt).map_err(io::Error::other)?.as_bytes())?;
    marker.sync_all()?;
    tree.sync_all()
}

pub(in crate::server::proton) fn install(library: &Library, stage: &Stage<'_>, receipt: &Receipt) -> io::Result<()> {
    let wrapped = wrapper(library.kind, stage)?;
    let (parent, name, tree) = match &wrapped {
        Some((path, dir)) => (&stage.directory, leaf(path)?, dir),
        None => (&stage.parent, OsStr::new(&stage.name), &stage.directory),
    };
    let row = registry::reserve(library, receipt, ("binary", None))?;
    sign(library.kind, tree, Signed { receipt, published: Published { family_dir: &row.family_dir, version_dir: &row.version_dir } })?;
    library.roots_attached()?;
    let family = layout::ensure(&library.published_root, &row.family_dir)?;
    stage.attached()?;
    if layout::identity(&layout::local_dir(parent, name)?)? != layout::identity(tree)? {
        return Err(conflict("改名前已验证的解包目录被替换"));
    }
    let result = renameat_with(parent, name, &family, row.version_dir.as_str(), RenameFlags::NOREPLACE);
    if result == Err(rustix::io::Errno::XDEV) {
        // 不能回退为逐项复制或清理原卷；完整的已验证暂存树保留在本任务内。
        return Err(io::Error::new(io::ErrorKind::CrossesDevices, "跨挂载不能原子发布，已保留解包原树"));
    }
    result?;
    parent.sync_all().map_err(pending)?;
    finish(library, &row, tree)
}

/// 即使在验证或解包时失败，也可能是重启后接手了已有意图。只撤销仍无具体目标的本任务预留。
pub(super) fn abort_absent(library: &Library, id: &str, job: i64) -> io::Result<()> {
    let Some(row) = registry::get_by_id(library.kind, id)? else {
        return Ok(());
    };
    if row.install_job != Some(job) || row.state != "publishing" {
        return Ok(());
    }
    match destination(library, &row) {
        Ok(None) => registry::abort(library.kind, id, job),
        // 外物占用或被替换的目录不是暂时错误。
        // 保留登记作为诊断，让请求报告永久冲突。
        Ok(Some(_)) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}
