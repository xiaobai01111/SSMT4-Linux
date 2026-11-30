//! 同卷候选共享落盘屏障，仍保留原逐叶回执格式；中断沿现有重放路径归还隔离物。

use super::{
    journal::{Journal, Record, State, Target, invalid},
    transaction::leaf,
};
use crate::server::filesystem::{FileMark, Isolation, leaf_mark};
use rustix::fs::syncfs;
use std::{ffi::OsStr, fs::File, io};

type ResultRow = (usize, io::Result<bool>);

pub(in crate::server::cache_management) type Candidate = (usize, Target, File);

struct Slot<'a> {
    // 相同的已固定父目录给隔离和卷屏障使用。
    parent: &'a File,
    index: usize,
    isolation: Isolation<'a>,
    record: Record,
    held: Option<File>,
    error: Option<io::Error>,
}

// 父目录来自首次授权，不能因为重开同名路径而授予替代卷删除权。
fn reserve_slot((index, target, held): Candidate, parent: &File) -> io::Result<Slot<'_>> {
    let isolation = Isolation::reserve_deferred(parent)?;
    let record = Record { version: 1, target, isolation: isolation.identity()?, state: State::Prepared };
    Ok(Slot { index, parent, isolation, held: Some(held), record, error: None })
}

pub(in crate::server::cache_management) fn delete_batch(
    journal: &Journal,
    targets: Vec<Candidate>,
    results: &mut Vec<ResultRow>,
) -> io::Result<()> {
    check_mount(&targets)?;
    let parents: Vec<_> = targets.iter().map(|(_, target, _)| target.open_parent()).collect();
    // 先重开原父并验证活动布局；只保留已经成功打开的候选。
    let mut slots = Vec::with_capacity(targets.len());
    for (candidate, parent) in targets.into_iter().zip(&parents) {
        let index = candidate.0;
        let reserved = parent.as_ref().map_err(copy_error).and_then(|parent| reserve_slot(candidate, parent));
        match reserved {
            Ok(slot) => slots.push(slot),
            Err(error) => results.push((index, Err(error))),
        }
    }
    release_slots(journal, &mut slots)?;
    results.extend(slots.into_iter().map(|slot| (slot.index, slot.error.map_or(Ok(true), Err))));
    Ok(())
}

fn check_mount(targets: &[Candidate]) -> io::Result<()> {
    let Some((_, first, _)) = targets.first() else {
        return Ok(());
    };
    let mount = first.parent().2;
    if targets.iter().all(|(_, target, _)| target.parent().2 == mount) {
        return Ok(());
    }
    Err(invalid("批量删除候选不在同一挂载"))
}

fn copy_error(error: &io::Error) -> io::Error {
    if let Some(issue) = crate::UiIssue::from_io(error) {
        return io::Error::new(error.kind(), issue.clone());
    }
    error.raw_os_error().map_or_else(|| io::Error::new(error.kind(), error.to_string()), io::Error::from_raw_os_error)
}

fn release_slots(journal: &Journal, slots: &mut [Slot<'_>]) -> io::Result<()> {
    let Some(volume) = slots.first().map(|slot| slot.parent) else {
        return Ok(());
    };
    // 隔离目录必须持久化，配置卷才能发布引用它的 Prepared 记录。
    save(journal, volume, slots.iter())?;
    for slot in slots.iter_mut() {
        journal.check_record(slot.isolation.token(), &slot.record)?;
        slot.isolate()?;
    }
    // 原名移动落盘后再保存新印记；之后重放才允许把空槽解释为已解绑。
    save(journal, volume, slots.iter())?;
    for slot in slots.iter_mut().filter(|slot| slot.error.is_none()) {
        journal.check_record(slot.isolation.token(), &slot.record)?;
        slot.discard();
    }
    finish(journal, volume, slots)
}

fn finish(journal: &Journal, volume: &File, slots: &[Slot<'_>]) -> io::Result<()> {
    let finalized = || slots.iter().filter(|slot| matches!(slot.record.state, State::Aborted | State::Committed));
    // 隔离名只有在已提交终态后才可移除，否则重放无法区分正文缺失和隔离目录丢失。
    save(journal, volume, slots.iter().filter(|slot| slot.record.state == State::Committed))?;
    finalized().try_for_each(|slot| slot.isolation.remove_empty())?;
    // 只有空隔离槽的移除落盘后，才回收有效终态记录。
    syncfs(volume)?;
    finalized().try_for_each(|slot| journal.erase_deferred(slot.isolation.token(), &slot.record))?;
    journal.barrier()
}

fn save<'a>(journal: &Journal, volume: &File, slots: impl Iterator<Item = &'a Slot<'a>>) -> io::Result<()> {
    journal.save_batch(volume, slots.map(|slot| (slot.isolation.token(), &slot.record)))
}

impl Slot<'_> {
    fn isolate(&mut self) -> io::Result<()> {
        let path = self.record.target.path();
        let name = leaf(&path)?;
        let held = self.held.take().ok_or_else(|| invalid("批次缺少原正文描述符"))?;
        // 此句柄活到改名核对结束，但不能跨过后面的解绑，否则内核不能立刻归还块。
        // 写日志期间换入的原名不会移走；允许同一组其余候选继续。
        let checked = self.verify_original(name, &held);
        match checked {
            Ok(()) => self.move_original(name),
            Err(error) => {
                self.abort(error);
                Ok(())
            }
        }
    }

    fn move_original(&mut self, name: &OsStr) -> io::Result<()> {
        self.isolation.take(name)?;
        let moved = self.isolation.body()?.ok_or_else(|| invalid("移动后缺少隔离正文"))?;
        if self.record.target.stamp.after_rename(&moved) {
            self.record.state = State::Isolated { leaf: moved };
            return Ok(());
        }
        // 竞争窗口里移入的替代物只能无覆盖归还，不删除新对象。
        self.isolation.restore(name)?;
        self.abort(invalid("移动时原名已被替换，已还原移入的文件"));
        Ok(())
    }

    fn verify_original(&self, name: &OsStr, held: &File) -> io::Result<()> {
        let target = &self.record.target;
        let pinned = FileMark::capture(held)?;
        if pinned != target.stamp {
            return Err(invalid("原正文已经变化"));
        }
        // 名称和描述符必须仍指向同一叶；根换绑不能通过目录句柄继续清理。
        let parent = target.open_parent()?;
        let named = leaf_mark(&parent, name)?;
        if named.as_ref() != Some(&pinned) {
            return Err(invalid("业务原名已经缺失或其文件身份发生变化"));
        }
        Ok(())
    }

    fn abort(&mut self, error: io::Error) {
        // 已证明没有移动原叶，也没有需要归还的正文。
        self.error = Some(error);
        self.record.state = State::Aborted;
    }

    fn discard(&mut self) {
        let State::Isolated { leaf } = &self.record.state else {
            return;
        };
        // 原卷换绑时留下现有 Isolated 记录，下一次恢复只能认领原卷。
        match self.record.target.open_parent().and_then(|_| self.isolation.discard(leaf)) {
            Ok(()) => self.record.state = State::Committed,
            Err(error) => self.error = Some(error),
        }
    }
}
