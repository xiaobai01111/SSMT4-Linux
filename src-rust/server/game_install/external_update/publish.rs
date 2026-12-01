//! 先隔离并验收原文件，再以无覆盖改名发布；任何竞争文件不得成为替换对象。

mod staged;

use super::{
    Change, at,
    disk::{Location, Stamp, Table, Target, regular},
    invalid,
    slots::Slots,
};
use crate::server::{game_install::manifest::Plan, task_cache};
use rustix::fs::{RenameFlags, renameat_with};
use std::{fs::File, io};

type Pinned = (File, Stamp);

// 暂存名和旧件名只由冻结成员序号导出，数据库不接受提供任意外部路径。
struct Publication<'a> {
    root: &'a File,
    place: Location<'a>,
    target: Target<'a>,
    change: &'a Change,
    slots: Slots,
    before: String,
    after: String,
}

// 宿主在每个成员前重新验证根；这里再从该根沿冻结路径定位叶子。
pub(crate) fn publish(root: (&File, &str), plan: &Plan, member: (&Change, &File)) -> io::Result<()> {
    apply(root, plan, member).map_err(|error| at(&member.0.path, error))
}

fn apply((root, token): (&File, &str), plan: &Plan, (change, staged): (&Change, &File)) -> io::Result<()> {
    let target = target_for(plan, change)?;
    let slots = Slots::reopen(root, token)?;
    let place = Location::materialize(root, target.path, &change.anchor)?;
    let current = place.file()?;
    let postimage = is_postimage(&target, change, current.as_ref())?;
    // 整个事务已结算时无需重建槽，只同步仍正确的目标。
    if postimage && slots.is_none() {
        place.check_current(root, target.path)?;
        place.require_file(current.as_ref().map(|(_, stamp)| *stamp))?;
        return place.dir.sync_all();
    }
    let slots = slots.map_or_else(|| begin((root, token), change, current.as_ref()), Ok)?;
    // 隔离文件不向外部清单暴露路径，单个成员名由序号唯一绑定。
    let txn = Publication {
        root,
        place,
        target,
        change,
        slots,
        before: format!("before-{}", change.index),
        after: format!("after-{}", change.index),
    };
    let result = if postimage { txn.replay(current.as_ref()) } else { txn.run(current, staged) };
    result.map_err(|error| at(&format!("隔离位置 {}/{}", txn.slots.name, txn.before), error))
}

fn target_for<'a>(plan: &'a Plan, change: &Change) -> io::Result<Target<'a>> {
    // 持久差异标识路径与编号，两者都须绑定同一份冻结清单才可写入。
    Table::new(plan)?.member(change.index).filter(|target| target.path == change.path).ok_or_else(|| invalid("更新成员与冻结计划不符"))
}

fn begin((root, token): (&File, &str), change: &Change, current: Option<&Pinned>) -> io::Result<Slots> {
    // 检出已知的冲突时连私有槽都不创建；需要续传时才打开旧的槽。
    check_preimage(change, current, false)?;
    Slots::reserve(root, token)
}

fn is_postimage(target: &Target<'_>, change: &Change, current: Option<&Pinned>) -> io::Result<bool> {
    // 仍是冻结原件便不必再读一遍；隔离之后用 SHA-256 证明未被换入。
    let expected = change.preimage.as_ref().map(|before| before.stamp);
    match current {
        Some((file, stamp)) if Some(*stamp) != expected => target.matches(file, *stamp),
        _ => Ok(false),
    }
}

fn check_preimage(change: &Change, current: Option<&Pinned>, parked: bool) -> io::Result<()> {
    let stamp = current.map(|(_, stamp)| *stamp);
    let expected = change.preimage.as_ref().filter(|_| !parked).map(|entry| entry.stamp);
    // 重试只能用已隔离的原件；并发占用原名必须保留，不能当成下一次替换。
    if stamp != expected {
        return Err(invalid("预览后的外部文件已变化，未覆盖当前名称"));
    }
    Ok(())
}

impl Publication<'_> {
    fn replay(&self, current: Option<&Pinned>) -> io::Result<()> {
        let before = self.read_before()?;
        self.check_location()?;
        self.place.require_file(current.map(|(_, stamp)| *stamp))?;
        // 改名可能已可见但尚未落盘，释放隔离原件前要补同步。
        self.slots.sync(&self.place.dir)?;
        self.discard(before.as_ref())?;
        // 提交记录之前若还有本次未用的副本，只能从已确权槽中单独移除。
        if regular(&self.slots.dir, &self.after)?.is_some() {
            return task_cache::remove_at(&self.slots.dir, &self.after);
        }
        Ok(())
    }

    fn run(&self, current: Option<Pinned>, staged: &File) -> io::Result<()> {
        let may_restore = current.is_none() && self.change.is_replacement();
        let mut before = self.resume_before(may_restore)?;
        check_preimage(self.change, current.as_ref(), before.is_some())?;
        let output = self.stage(staged)?;
        // 大文件暂存可能耗时；只有此时才重查根与原名并开始改动正文。
        self.check_location()?;
        if current.is_some() {
            before = Some(self.park(current.as_ref().map(|(_, stamp)| *stamp))?);
        }
        self.check_parked(before.as_ref())?;
        self.land(output)?;
        self.discard(before.as_ref())
    }

    fn resume_before(&self, may_restore: bool) -> io::Result<Option<Pinned>> {
        match self.read_before() {
            Err(error) if may_restore => {
                // 停机也可能截断核对失败后的还原；原名空闲时把竞争者移回。
                self.check_location()?;
                self.restore()?;
                Err(error)
            }
            found => found,
        }
    }

    fn check_parked(&self, before: Option<&Pinned>) -> io::Result<()> {
        if let Some((file, stamp)) = before
            && let Err(error) = stamp.check(file)
        {
            self.restore()?;
            return Err(error);
        }
        Ok(())
    }

    fn check_location(&self) -> io::Result<()> {
        self.slots.check(self.root)?;
        self.place.check_current(self.root, self.target.path)
    }

    // 原件位于同卷隔离槽，重放不需要信任此刻原名下的任何文件。
    fn read_before(&self) -> io::Result<Option<Pinned>> {
        let old = regular(&self.slots.dir, &self.before)?;
        let Some((file, stamp)) = &old else { return Ok(None) };
        let frozen = self.change.preimage.as_ref().ok_or_else(|| invalid("新增成员不应有隔离原件"))?;
        if !frozen.matches_moved(file, *stamp)? {
            return Err(invalid("隔离原件与冻结证据不符，原件保留"));
        }
        Ok(old)
    }

    fn park(&self, stamp: Option<Stamp>) -> io::Result<Pinned> {
        self.place.require_file(stamp)?;
        renameat_with(&self.place.dir, self.place.name, &self.slots.dir, self.before.as_str(), RenameFlags::NOREPLACE)?;
        self.slots.sync(&self.place.dir)?;
        // 检查和改名之间路径可能换入；无覆盖还原失败时旧对象留在已报告的隔离位置。
        self.resume_before(true)?.ok_or_else(|| invalid("隔离后的原件丢失，未发布替换文件"))
    }

    fn restore(&self) -> io::Result<()> {
        renameat_with(&self.slots.dir, self.before.as_str(), &self.place.dir, self.place.name, RenameFlags::NOREPLACE)?;
        self.slots.sync(&self.place.dir)
    }

    fn land(&self, output: Pinned) -> io::Result<()> {
        // 读取的临时句柄不是发布授权；交接仍取保留槽中的独立普通文件。
        let (file, stamp) = output;
        stamp.check(&file)?;
        // 持有已验证 inode，也核对即将交给内核的暂存名称未被换入。
        if regular(&self.slots.dir, &self.after)?.map(|(_, found)| found) != Some(stamp) {
            return Err(invalid("发布前暂存名称已更换，原件保留"));
        }
        // 提交前先同步数据所属的目录，再同步改名涉及的两个父目录。
        self.check_location()?;
        self.slots.dir.sync_all()?;
        renameat_with(&self.slots.dir, self.after.as_str(), &self.place.dir, self.place.name, RenameFlags::NOREPLACE)?;
        self.slots.sync(&self.place.dir)?;
        // 原名若在移入后立刻遭更换，仍保留私有槽中的旧件供人工确认。
        let current = self.place.file()?.map(|(_, stamp)| stamp);
        if !current.is_some_and(|current| stamp.moved_to(current)) {
            return Err(invalid("发布后外部文件被换入，原件保留"));
        }
        self.place.check_current(self.root, self.target.path)
    }

    // 只释放已完成名称对应的原件，其他成员与未知文件从不递归删除。
    fn discard(&self, before: Option<&Pinned>) -> io::Result<()> {
        let Some((file, stamp)) = before else { return Ok(()) };
        // 发布名落盘后才清理原件，并在释放前再检查通过已打开句柄发生的改写。
        stamp.check(file)?;
        if regular(&self.slots.dir, &self.before)?.map(|(_, stamp)| stamp) != Some(*stamp) {
            return Err(invalid("隔离原件已变化，未清理"));
        }
        task_cache::remove_at(&self.slots.dir, &self.before)
    }
}
