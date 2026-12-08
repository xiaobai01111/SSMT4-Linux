//! 受管补回只记录缺件和已有祖先，不冻结旧件预像，也不取得覆盖权限。

use super::{Change, Delta, FileProgress, Location, Sources, Table, Target, at, invalid, mark, visit};
use crate::server::{
    filesystem::{descriptor, write_new_at},
    game_install::{manifest::Plan, rules::Applied},
};
use std::{
    fs::File,
    io::{self, Read},
};

pub(in crate::server::game_install) enum RepairScan {
    Match(Delta),
    Unproven,
    Conflict(String),
}

// 扫描不会创建路径；只有已确认的发布流程可以实例化缺失目录。
pub(in crate::server::game_install) fn repair_scan(
    (root, plan): (&File, &Plan),
    (stop, overlay): (&dyn Fn() -> bool, Option<&Applied>),
    report: FileProgress<'_>,
) -> io::Result<RepairScan> {
    let table = Table::new(plan)?;
    let sources = Sources::new(plan);
    let mut missing = Missing { plan, needed: vec![false; sources.slots()], changes: Vec::new(), witnessed: false };
    let total = table.len();
    // 清单顺序用于差异分页和后续按原序号重试，不随当前目录顺序变化。
    for (done, (index, target)) in table.iter().enumerate() {
        running(stop)?;
        // 规则证据由宿主先验收。不用规则修改后的字节断定版本，也不复活禁用文件。
        let covered = overlay.is_some_and(|state| state.covers(target.path));
        if covered {
            report(done + 1, total, target.path, 0, 0);
            continue;
        }
        let conflict = visit((done, total, target.path), report, |report| missing.inspect((root, index, &target), (stop, report)))?;
        if conflict {
            return Ok(RepairScan::Conflict(target.path.to_owned()));
        }
    }
    missing.finish(sources)
}

struct Missing<'a> {
    plan: &'a Plan,
    needed: Vec<bool>,
    changes: Vec<Change>,
    witnessed: bool,
}

impl Missing<'_> {
    fn inspect(
        &mut self,
        (root, index, target): (&File, usize, &Target<'_>),
        (stop, report): (&dyn Fn() -> bool, &mut dyn FnMut(u64, u64)),
    ) -> io::Result<bool> {
        let place = Location::locate(root, target.path)?;
        if let Some((file, stamp)) = place.file()? {
            let matches = target.compare_interruptible((&file, stamp), (stop, &mut |read| report(read, stamp.size)))?;
            // 已打开的文件必须仍是当前名称指向的文件，才能证明发布版本。
            place.check_current(root, target.path)?;
            place.require_file(Some(stamp))?;
            self.witnessed |= matches && stamp.size != 0;
            return Ok(!matches);
        }
        // 不为缺件构造替换预像，即使重试也只准填补空槽。
        mark(self.plan, index, &mut self.needed)?;
        self.changes.push(Change { path: target.path.to_owned(), index, preimage: None, anchor: place.anchor()? });
        Ok(false)
    }

    fn finish(self, sources: Sources<'_>) -> io::Result<RepairScan> {
        // 空文件的字节在多个版本中相同，不能独自证明这一套缺件属于哪一版。
        if !self.witnessed {
            return Ok(RepairScan::Unproven);
        }
        // 重复引用的传输块只计算一次，保持确认页和实际下载字节一致。
        let assets: Vec<_> = self.needed.into_iter().enumerate().filter_map(|(index, take)| take.then_some(index)).collect();
        let download_bytes = sources.bytes(&assets)?;
        Ok(RepairScan::Match(Delta { changes: self.changes, assets, download_bytes }))
    }
}

pub(in crate::server::game_install) fn contains_repair_target(plan: &Plan, path: &str) -> io::Result<bool> {
    Ok(Table::new(plan)?.iter().any(|(_, target)| target.path == path))
}

// 索引只在各自冻结表内有效，跨清单按路径及完整目标描述比对。
pub(in crate::server::game_install) fn same_repair_targets(current: &Plan, frozen: &Plan, delta: &Delta) -> io::Result<bool> {
    // 仅比较用户将补回的成员；新清单可能新增与本次确认无关的文件。
    let selected = Table::new(current)?;
    let mut expected = std::collections::HashMap::with_capacity(delta.changes.len());
    for change in &delta.changes {
        let target = target_for(&selected, change)?;
        expected.insert(target.path, target);
    }
    // 无选择时无需打开另一张目标表；有选择则每个路径都必须找到。
    if expected.is_empty() {
        return Ok(true);
    }
    for (_, target) in Table::new(frozen)?.iter() {
        let Some(selected) = expected.remove(target.path) else { continue };
        if selected != target {
            return Ok(false);
        }
        if expected.is_empty() {
            // 后续未选择的目标不能改变这轮已确认的范围。
            return Ok(true);
        }
    }
    Ok(false)
}

// 令牌里的索引必须同时匹配冻结路径，并且仍标记为新增。
fn target_for<'a>(table: &Table<'a>, change: &Change) -> io::Result<Target<'a>> {
    table
        .member(change.index)
        .filter(|t| t.path == change.path && !change.is_replacement())
        .ok_or_else(|| invalid("补回路径与冻结清单不符"))
}

pub(in crate::server::game_install) fn check_missing((root, plan): (&File, &Plan), delta: &Delta, retry: bool) -> io::Result<()> {
    let table = Table::new(plan)?;
    for change in &delta.changes {
        let target = target_for(&table, change)?;
        if retry {
            // 已发布成员不再要求缺失；仍须证明每个冻结改动是清单中的缺件。
            continue;
        }
        require_missing(root, target.path, change)?;
    }
    Ok(())
}

fn require_missing(root: &File, path: &str, change: &Change) -> io::Result<()> {
    let place = Location::locate(root, path)?;
    // 即使目标依旧缺失，同名换入的父目录也不继承确认授权。
    if place.anchor()? != change.anchor || place.file()?.is_some() {
        return Err(at(path, invalid("预览后的文件或父目录已改变，未执行补回")));
    }
    Ok(())
}

// 不要求此前登记的其他文件再次匹配，但这次授权补回的所有成员都须校验。
pub(in crate::server::game_install) fn verify_repaired(
    (root, plan): (&File, &Plan),
    delta: &Delta,
    (stop, report): (&dyn Fn() -> bool, FileProgress<'_>),
) -> io::Result<()> {
    let table = Table::new(plan)?;
    for (done, change) in delta.changes.iter().enumerate() {
        running(stop)?;
        let target = target_for(&table, change)?;
        visit((done, delta.changes.len(), target.path), report, |report| verify_target(root, &target, (stop, report)))?;
    }
    Ok(())
}

fn verify_target(root: &File, target: &Target<'_>, (stop, report): (&dyn Fn() -> bool, &mut dyn FnMut(u64, u64))) -> io::Result<()> {
    let place = Location::locate(root, target.path)?;
    let (file, stamp) = place.file()?.ok_or_else(|| invalid("补回后无法读取目标"))?;
    if !target.compare_interruptible((&file, stamp), (stop, &mut |read| report(read, stamp.size)))? {
        return Err(invalid("补回后的目标已改变"));
    }
    place.check_current(root, target.path)?;
    // 内容和目录项都重新查验，随后持久化目录，才能让工人登记完成。
    place.require_file(Some(stamp))?;
    place.dir.sync_all()
}

pub(in crate::server::game_install) fn publish_missing(
    (root, plan): (&File, &Plan),
    (change, staged): (&Change, &File),
    signals: (&dyn Fn() -> bool, impl FnOnce() -> io::Result<()>),
) -> io::Result<()> {
    Table::new(plan)
        .and_then(|table| target_for(&table, change))
        .and_then(|target| publish_at(root, (&target, change, staged), signals))
        .map_err(|error| at(&change.path, error))
}

fn publish_at(
    root: &File,
    (target, change, staged): (&Target<'_>, &Change, &File),
    (stop, attached): (&dyn Fn() -> bool, impl FnOnce() -> io::Result<()>),
) -> io::Result<()> {
    let place = Location::materialize(root, target.path, &change.anchor)?;
    place.require_file(None)?;
    write_new_at(&place.dir, place.name.as_ref(), |output| {
        // 暂存件在检查通过前不占用目标名；失败不能留下半成品作为正式文件。
        copy_missing((staged, output), target, stop)?;
        // 新文件进入目录前再验收登记、父目录和空槽，拒绝覆盖后到的文件。
        running(stop)?;
        attached()?;
        place.check_current(root, target.path)?;
        place.require_file(None)
    })
}

fn copy_missing((staged, output): (&File, &mut File), target: &Target<'_>, stop: &dyn Fn() -> bool) -> io::Result<()> {
    // 只读取足以确认长度的字节，不让异常介质把临时文件无限撑大。
    let mut input = File::open(descriptor(staged))?.take(target.size.saturating_add(1));
    let mut bytes = [0; 64 * 1024];
    loop {
        running(stop)?;
        let count = input.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        std::io::Write::write_all(output, &bytes[..count])?;
    }
    // 搬运结束不等于符合清单，发布前再校验目标自己的整文件摘要。
    let stamp = super::disk::Stamp::capture(output)?;
    if !target.compare_interruptible((output, stamp), (stop, &mut |_| {}))? {
        return Err(invalid("补回文件与已确认版本的摘要不符"));
    }
    Ok(())
}

fn running(stop: &dyn Fn() -> bool) -> io::Result<()> {
    if stop() { Err(io::Error::new(io::ErrorKind::Interrupted, "游戏文件补回已中断")) } else { Ok(()) }
}
