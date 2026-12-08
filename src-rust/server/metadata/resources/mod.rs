//! 总索引、子清单与账本作为一组恢复；程序来源和各本地游戏包有独立稳定键。
//! 恢复点只存逻辑值；原件的保全和发布进度由同卷批次记录。

use super::{
    Item, configuration,
    plan::{ReadOnly, StageBudget},
};
use crate::server::{
    filesystem::{open_child, open_existing},
    resource_updater::{
        disk::Disk,
        game::recovery_metadata as game,
        manifest::{self, PACKAGE},
        metadata_pending,
    },
};
use serde_json::Value;
use std::{collections::BTreeMap, fs::File, io, path::Path};

mod batch;
pub(super) use batch::Ticket;
mod budget;
mod credentials;
mod format;
mod scan;
mod tree;

#[cfg(test)]
use crate::server::resource_updater::manifest::INDEX;
pub(in crate::server) use credentials::{merge_credentials, redact};
pub(in crate::server) use format::{program_value, toml_bytes, toml_value};
pub(super) use scan::{BUSY_REASON, ROOT_SCOPE, capture, lock_still_busy};
pub(in crate::server) use tree::tree_value;

// 恢复批次共用文件路径白名单；None 仅表示通过账本验证后允许删除的清单。
type Changes = BTreeMap<String, Option<Vec<u8>>>;

const TREE: &str = "resource-manifests";
const GAME: &str = "local-game-package";
pub(in crate::server) const PROGRAM: &str = "program-sources";
const PROGRAM_PATH: &str = "SSMT4-Linux/sources.toml";

// 计划分派只认稳定类别；活动数据目录的名称与位置不进入恢复键。
pub(super) fn is_kind(kind: &str) -> bool {
    matches!(kind, TREE | GAME | PROGRAM)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid resource metadata or inconsistent ledger")
}

pub(super) fn busy_error() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, crate::UiIssue::new(BUSY_REASON, "资源忙，稍后复查"))
}

fn try_write_lock(directory: &File) -> io::Result<()> {
    directory.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => busy_error(),
        std::fs::TryLockError::Error(error) => error,
    })
}

// 链接、权限和类型错误都不代表文件不存在，必须继续向计划层报告。
fn optional<T>(value: io::Result<T>) -> io::Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// 业务写者先持资源锁，源发布成功并回读后才确认这次恢复点。
pub(in crate::server) fn prepare_tree(before: Option<&Value>, after: Option<&Value>) -> io::Result<Option<String>> {
    super::prepare_change((TREE, "tree"), before, after)
}

// 每个本地包有独立可信头，更新一个包不能认可其他包的异常变化。
pub(in crate::server) fn prepare_package(id: &str, before: Option<&Value>, after: &Value) -> io::Result<Option<String>> {
    super::prepare_change((GAME, id), before, Some(after))
}

// 白名单由类别解析器重建，不使用恢复条目提供的任意目标路径。
fn changes(root: Option<&File>, item: &Item) -> io::Result<Changes> {
    if item.value["formatVersion"] != 1 || item.value["deleted"] == true {
        return Err(invalid());
    }
    match (item.kind.as_str(), item.key.as_str()) {
        (TREE, "tree") => tree::restore_files(root, item),
        (PROGRAM, "program") => format::program_files(root, item),
        (GAME, _) => game::changes(root.ok_or_else(invalid)?, item),
        _ => Err(invalid()),
    }
}

// 未结记录留给正常资源发布流程恢复，异常处理不能与它竞争。
fn ensure_no_publication(data: &File) -> io::Result<()> {
    if metadata_pending(data)? {
        return Err(io::Error::other("Resource publication is still pending"));
    }
    Ok(())
}

// 预检不创建资源根；有中断日志时改由日志核对前态和已发布后态。
pub(super) fn preflight(data: &Path, _: &Path, item: &Item) -> io::Result<()> {
    check_target(data, item, None)
}

pub(super) fn preflight_write(data: &Path, item: &Item, budget: &mut StageBudget) -> io::Result<()> {
    check_target(data, item, Some(budget))
}

fn check_target(data: &Path, item: &Item, budget: Option<&mut StageBudget>) -> io::Result<()> {
    let data = open_existing(data)?;
    ensure_no_publication(&data)?;
    let root = existing_target(&data, item)?;
    if let Some(root) = &root {
        batch::require_idle(root, item)?;
    }
    let changes = changes(root.as_ref(), item)?;
    if let Some(budget) = budget {
        // 批次在目标根创建同卷档案；缺失该根时由发布者在数据目录下创建。
        ReadOnly::Target.check(root.as_ref().unwrap_or(&data))?;
        if let Some(root) = &root {
            batch::check_destinations(root, item, changes.keys().map(String::as_str))?;
        }
        budget::include(budget, (&data, root.as_ref()), (item, &changes))?;
    }
    Ok(())
}

pub(super) fn require_idle(data: &Path, item: &Item) -> io::Result<()> {
    if let Some(root) = existing_target(&open_existing(data)?, item)? {
        batch::require_idle(&root, item)?;
    }
    Ok(())
}

// 只读核对可确认批次是否归档；它不得要求目标可写。
pub(super) fn check_bound(data: &Path, item: &Item, ticket: &Ticket) -> io::Result<bool> {
    check_batch(data, item, (ticket, false))
}

fn check_batch(data: &Path, item: &Item, (ticket, write): (&Ticket, bool)) -> io::Result<bool> {
    let data = open_existing(data)?;
    ensure_no_publication(&data)?;
    let root = existing_target(&data, item)?.ok_or_else(invalid)?;
    batch::check(&root, item, (ticket, write))
}

pub(super) fn preflight_bound(data: &Path, item: &Item, ticket: &Ticket) -> io::Result<()> {
    check_batch(data, item, (ticket, true)).map(drop)
}

fn existing_target(data: &File, item: &Item) -> io::Result<Option<File>> {
    let root = optional(Disk::open_directory(data, "resource"))?;
    // 本地包按已核验的身份定位，不能为丢失的包创建空壳。
    if item.kind == GAME {
        return root.map(|root| game::target(&root, item)).transpose();
    }
    Ok(root)
}

// 布局独占在外层取得；同一资源锁仍覆盖预检后的最后一次核对及实际发布。
pub(super) fn restore(
    data: &File,
    (item, ticket): (&Item, Option<&Ticket>),
    register: impl FnOnce(&Ticket) -> io::Result<()>,
) -> io::Result<()> {
    ensure_no_publication(data)?;
    // 计划回读后也可能遇到正常写者；写入阶段同样不等待资源锁。
    let root = if item.kind == GAME { Disk::open_directory(data, "resource")? } else { open_child(data, Path::new("resource"))? };
    try_write_lock(&root)?;
    let _program = if item.kind == PROGRAM {
        let directory = optional(Disk::parent_at(&root, PROGRAM_PATH, false))?;
        if let Some((dir, _)) = &directory {
            try_write_lock(dir)?;
        }
        directory
    } else {
        None
    };
    let published = if item.kind == GAME {
        game::target(&root, item).and_then(|package| batch::apply(&package, (item, ticket), register))
    } else {
        batch::apply(&root, (item, ticket), register)
    };
    // fork 的子进程可能短时继承描述符；主动解锁也覆盖发布失败的路径。
    published.and(root.unlock())
}

#[cfg(test)]
mod tests;
