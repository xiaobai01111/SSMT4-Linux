//! 批次日志处于活动卷上；已发布后态可重试同步，其他任何变化要求重新检查。

use super::{Item, ReadOnly};
use std::{fs::File, io};

mod files;
mod journal;
mod verify;

pub(in crate::server::metadata) use journal::Ticket;
pub(super) use journal::require_idle;

// 布局独占和资源目录锁由调用方负责，日志操作不反向获取 Metadata 锁。
pub(super) fn check(root: &File, item: &Item, (ticket, write): (&Ticket, bool)) -> io::Result<bool> {
    let (directory, journal, phase) = journal::load(root, item, ticket)?;
    let published = phase == journal::Phase::Archived;
    // 完成的批次只需可回读，不需要写权限或可创建新叶子。
    if write && !published {
        ReadOnly::Target.check(root)?;
        ReadOnly::Target.check(&directory)?;
        check_destinations(root, item, journal.files.iter().map(|file| file.path.as_str()))?;
    }
    Ok(published)
}

// 预检只查白名单中已存在的父目录，缺目录的创建权仍留在发布步骤。
pub(super) fn check_destinations<'a>(root: &File, item: &Item, paths: impl IntoIterator<Item = &'a str>) -> io::Result<()> {
    for path in paths {
        files::check_destination(root, item, path)?;
    }
    Ok(())
}

// 后态已发布时只补同步；否则只有仍为同一原件的前态可以继续发布。
fn publish_one((root, directory): (&File, &File), item: &Item, entry: (usize, &journal::Swap)) -> io::Result<()> {
    use verify::Position;
    let position = verify::position((root, directory), item, entry)?;
    let published = match position {
        Position::Ready => {
            files::publish((root, directory), item, entry)?;
            match verify::position((root, directory), item, entry)? {
                Position::Published(file) => file,
                Position::Ready => return Err(verify::changed()),
            }
        }
        Position::Published(file) => file,
    };
    files::sync_published((root, directory), (item, &entry.1.path), published)
}

pub(super) fn apply(
    root: &File,
    (item, ticket): (&Item, Option<&Ticket>),
    register: impl FnOnce(&Ticket) -> io::Result<()>,
) -> io::Result<()> {
    let fresh;
    let ticket = match ticket {
        Some(ticket) => ticket,
        None => {
            // 先把同卷暂存身份交给恢复计划记账，再开始移动公开文件。
            fresh = journal::snapshot(root, item)?;
            register(&fresh)?;
            &fresh
        }
    };
    resume(root, item, ticket)
}

fn resume(root: &File, item: &Item, ticket: &Ticket) -> io::Result<()> {
    let (directory, journal, phase) = journal::load(root, item, ticket)?;
    match phase {
        journal::Phase::Prepared => journal::activate(root, item, &journal)?,
        // 活动槽仍属于这张票据；重试依照日志继续，不创建第二个批次。
        journal::Phase::Active => {}
        journal::Phase::Archived => return root.sync_all(),
    }
    for entry in journal.files.iter().enumerate() {
        publish_one((root, &directory), item, entry)?;
    }
    // 整组复查后才释放活动槽；部分发布仍留给同一票据续跑。
    if verify::progress((root, &directory), item, &journal)? != verify::Progress::Published {
        return Err(verify::changed());
    }
    journal::finish(root, item, &journal)
}

#[cfg(test)]
mod tests;
