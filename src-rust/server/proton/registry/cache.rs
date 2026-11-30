//! 根级组件操作和单任务归档使用不同的历史依据，
//! 未结操作只能由原登记流程处理。

use super::{Kind, Row, journal, transition::committed};
use crate::server::{
    cache_management::{Claim, Inventory, Owner, Reason, Release, Source, Usage},
    filesystem::open_existing,
    proton::workspace::CacheLease,
};
use std::{fs::File, io, path::Path};

pub(crate) fn cache_scan_root(root: &Path, out: &mut Inventory) -> io::Result<()> {
    let cache = open_existing(root)?;
    // 一份损坏的类别日志不能阻止其他类别证明自己的缓存。
    for kind in [Kind::Proton, Kind::Dxvk, Kind::Vkd3d] {
        if let Err(error) = observe((root, &cache), kind, out) {
            out.issues.push(format!("{} 操作凭据：{error}", kind.label()));
        }
    }
    Ok(())
}

pub(in crate::server::proton) fn release_root(root: &Path, request: &Release<'_>) -> io::Result<bool> {
    let kind = [Kind::Proton, Kind::Dxvk, Kind::Vkd3d]
        .into_iter()
        .find(|kind| request.expected.path == root.join(journal::name(*kind)))
        .ok_or_else(|| {
            io::Error::other(crate::UiIssue::new("cache.reason.componentCategoryUnregistered", "组件操作凭据不属于已登记类别"))
        })?;
    let lease = CacheLease::acquire(root, kind)?;
    let cache = open_existing(root)?;
    let mut found = request.inventory(root)?;
    // 迁入及卸载凭据只能由原操作使用。这里只按同类别的发布历史重新判定。
    let Some(file) = observe((root, &cache), kind, &mut found)? else {
        return Ok(false);
    };
    let fresh = request.find(&found)?;
    lease.attached()?;
    request.unlink(fresh, &cache, &file)
}

fn observe((root, cache): (&Path, &File), kind: Kind, out: &mut Inventory) -> io::Result<Option<File>> {
    // 解析凭据与登记文件用同一描述符，
    // 防止路径改名后把旧归属绑定到新日志。
    let Some((file, row)) = journal::inspect(cache, kind)? else {
        return Ok(None);
    };
    let usage = usage(kind, &row, out);
    let claim = Claim {
        owner: Owner { source: Source::Proton, task: row.install_job, label: kind.label().into() },
        key: format!("{}/intent/{}/{}/{}", kind.directory(), row.install_job.unwrap_or_default(), row.id, row.state),
        usage,
        reason: match (usage, row.state.as_str()) {
            (Usage::Released(_), _) => Reason::known("cache.reason.componentRegistrySettled", "组件登记已提交，操作日志可回收"),
            (_, "migrating") => Reason::known("cache.reason.componentImportPending", "组件旧库迁入仍由原迁入流程对账"),
            (_, "removing") => Reason::known("cache.reason.componentRemovalPending", "组件卸载隔离仍由原卸载流程对账"),
            _ => Reason::known("cache.reason.componentPublicationPending", "组件发布仍需此操作日志"),
        },
    };
    out.observe(claim, root.join(journal::name(kind)), &file)?;
    Ok(Some(file))
}

fn usage(kind: Kind, row: &Row, out: &mut Inventory) -> Usage {
    // 迁入和卸载的隔离现场始终交给原业务重放，
    // 此入口仅认领已结安装的发布凭据。
    if row.state != "publishing" {
        return Usage::RecoveryRequired;
    }
    let state = out.database().ok_or_else(|| out.database_error()).and_then(|db| committed(db, kind, row).map_err(io::Error::other));
    match state {
        // 文件的修改时间早于提交，旧操作没有可证明的释放时间。
        Ok(true) => Usage::Released(None),
        Ok(false) => Usage::RecoveryRequired,
        Err(error) => {
            out.issues.push(format!("{} 操作结算：{error}", kind.label()));
            Usage::RecoveryRequired
        }
    }
}
