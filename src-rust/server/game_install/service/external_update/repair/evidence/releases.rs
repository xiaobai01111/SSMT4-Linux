//! 收据只证明起始安装；由现存的完整发布文件决定可以补回哪一版。

use super::super::Service;
use super::{Applied, Installed, Plan, Proof, PublisherOnly, Site, insufficient, original};
use crate::server::game_install::{
    external_update::{self, Delta, FileProgress, RepairScan},
    manifest::{self, Install},
};
use rusqlite::Connection;
use std::io;

pub(in super::super) fn release(
    (service, db): (&Service, &Connection),
    (row, site): (&Installed, &Site),
    (stop, progress): (&dyn Fn() -> bool, FileProgress<'_>),
) -> io::Result<(Plan, Delta, Proof)> {
    // 先验收原始介质类型，不用当前资源中后来新增的文件表代替安装收据。
    let frozen = original(db, row, &site.root)?;
    require_file_targets(&frozen.install)?;
    let overlay = site.overlay(row)?;
    // 规则证据随本次检查冻结，扫描不将规则写过的内容算作发行版目击。
    let revision = service.install_source(&row.game_id)?.revision;
    let current = manifest::freeze(&row.game_id, (&row.channel, &row.quality), &revision)?;
    let proof = Proof { site: site.identity, revision, overlay_stamp: overlay.as_ref().map(Applied::repair_stamp).transpose()? };
    require_same_layout((&current, &frozen), row)?;
    let (plan, delta) = select((current, frozen), (site, overlay.as_ref()), (stop, progress))?;
    Ok((plan, delta, proof))
}

// 就算能验证安装程序原字节，也不能据此给它后来写出的游戏正文授信。
fn require_file_targets(install: &Install) -> io::Result<()> {
    match install {
        Install::Installer { .. } | Install::Archive { setup: Some(_), .. } => Err(io::Error::other(PublisherOnly)),
        Install::Files {} | Install::Blocks { .. } | Install::PatcherPak { .. } => Ok(()),
        _ => Err(insufficient("没有这类安装的逐文件下载清单，不能安全补回")),
    }
}

fn require_same_layout((current, frozen): (&Plan, &Plan), row: &Installed) -> io::Result<()> {
    // 只认同一目录和介质类型；不能把原安装解释成另一种部署。
    if current.folder != row.folder || std::mem::discriminant(&current.install) != std::mem::discriminant(&frozen.install) {
        return Err(insufficient("当前认证清单的目录或安装形式与原登记不同，不能确认补回范围"));
    }
    Ok(())
}

fn select(
    (current, frozen): (Plan, Plan),
    (site, overlay): (&Site, Option<&Applied>),
    (stop, progress): (&dyn Fn() -> bool, FileProgress<'_>),
) -> io::Result<(Plan, Delta)> {
    let current_scan = external_update::repair_scan((&site.body, &current), (stop, overlay), progress)?;
    // 同一目标表不必再次扫盘；此时可以准确指出第一个冲突成员。
    if current.target_sha256 == frozen.target_sha256 {
        return identical(current, current_scan);
    }
    // 目标不同时仍要扫描旧版；当前版表面匹配不足以排除旧版本。
    let original_scan = external_update::repair_scan((&site.body, &frozen), (stop, overlay), progress)?;
    match (current_scan, original_scan) {
        (RepairScan::Match(delta), RepairScan::Conflict(path)) => {
            let shared = external_update::contains_repair_target(&current, &path)?;
            select_current((current, &frozen), delta, shared)
        }
        (RepairScan::Match(delta), RepairScan::Match(_)) => select_current((current, &frozen), delta, false),
        (RepairScan::Conflict(path), RepairScan::Match(delta)) => select_original((&current, frozen), delta, &path),
        _ => Err(conflict()),
    }
}

// 摘要一致也不是版本证据：仍要有现存的发布文件，且正文无冲突。
fn identical(current: Plan, scan: RepairScan) -> io::Result<(Plan, Delta)> {
    match scan {
        RepairScan::Match(delta) => Ok((current, delta)),
        RepairScan::Conflict(path) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("正文 {path} 与认证版本不同，不能确定它是本地修改还是其他版本；未覆盖文件"),
        )),
        RepairScan::Unproven => Err(insufficient("缺少能确认实际游戏版本的现存发布文件；未下载或补写")),
    }
}

fn select_current((current, frozen): (Plan, &Plan), delta: Delta, shared_conflict: bool) -> io::Result<(Plan, Delta)> {
    // 共享冲突能排除旧版；若没有这样的证据，只接受同版本中两个清单一致的缺件。
    if shared_conflict || current.version == frozen.version && external_update::same_repair_targets(&current, frozen, &delta)? {
        return Ok((current, delta));
    }
    Err(conflict())
}

fn select_original((current, frozen): (&Plan, Plan), delta: Delta, path: &str) -> io::Result<(Plan, Delta)> {
    // 旧版也要有共享的现存差异证明，且当前来源必须仍认可拟补回的字节。
    if current.version == frozen.version || !external_update::contains_repair_target(&frozen, path)? {
        return Err(conflict());
    }
    if !external_update::same_repair_targets(&frozen, current, &delta)? {
        return Err(conflict());
    }
    Ok((frozen, delta))
}

fn conflict() -> io::Error {
    insufficient("无法确认磁盘上的确切发布版本：可能已由发行商更新、文件已修改，或缺少足够的现存证据")
}
