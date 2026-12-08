//! 私有父任务结算后回收子传输。每个文件都须单独确权，不能递归清空缓存目录。

use super::{
    DownloadSpec, Generation, MemberPlan, Phase, Record, Slot, Stage, Stamp, TaskId, TransferJournal, cache,
    game_members::{Kind, check_request},
    index, invalid, ledger, reconcile, request, retry,
};
use crate::server::{
    filesystem::{descriptor, remove_held_dir, storage_volume},
    game_install::retire::candidate,
};
use rustix::fs::{AtFlags, unlinkat};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, BufReader},
};

impl TransferJournal {
    pub(in super::super) fn retire_private_members(&self, frozen: &dyn MemberPlan, mut forget: impl FnMut(TaskId)) -> io::Result<()> {
        if !(frozen.is_migoto() || frozen.is_external_update()) || frozen.root() != self.journal.root {
            return Err(invalid("退役凭据不属于当前缓存的私有计划"));
        }
        // 只重新打开已有目录；没有私有日志可回收时不创建任何目录。
        let (_, parent) = cache::open_task(frozen.root(), frozen.parent())?;
        let Some(transfers) = candidate(cache::local_child(&parent, "transfers".as_ref()))? else {
            return Ok(());
        };
        // 启动已跳过有父历史的子日志；回放必须以实际目录为准，而非内存索引。
        for entry in fs::read_dir(descriptor(&transfers))? {
            let name = entry?.file_name();
            // 只接受父范围内的规范数字名，未知叶子留给用户。
            let Some(member) = index::canonical_index(&name) else {
                continue;
            };
            let Some(id) = candidate(frozen.id_at(member))? else {
                continue;
            };
            let Some(dir) = candidate(cache::local_child(&transfers, &name))? else {
                continue;
            };
            if self.retire_slot((frozen, member), (id, &dir), &mut forget)? {
                remove_empty(&transfers, &name, &dir)?;
            }
        }
        remove_empty(&parent, "transfers".as_ref(), &transfers)
    }

    fn retire_slot(
        &self,
        (frozen, member): (&dyn MemberPlan, usize),
        (id, dir): (TaskId, &File),
        forget: &mut impl FnMut(TaskId),
    ) -> io::Result<bool> {
        // 与写入回执的工人共用分片锁，不能一边清理一边提交新代。
        let guard = self.task_lock(id)?;
        // 缺少提交点可以重放请求清理；无法确权的提交点不能当作缺失。
        let Some(transfer) = candidate(cache::open_record(dir, "transfer.json".as_ref()))? else {
            return Ok(false);
        };
        let Some(request_file) = candidate(cache::open_record(dir, "request.json".as_ref()))?.flatten() else {
            return Ok(false);
        };
        // 保持原请求的描述符，直至已比对其最后一次打开的身份。
        let request_stamp = Stamp::capture(&request_file)?;
        let Some(spec) = inspect_request(&request_file, id, (frozen, member))? else {
            return Ok(false);
        };
        if let Some(file) = transfer {
            // 在分片锁内清理磁盘及索引，之后才能调用会再取队列锁的通知。
            let slot = Slot { parent: frozen.parent(), member };
            if !self.retire_commit((frozen, slot), (dir, id), (&file, &spec))? {
                return Ok(false);
            }
            let registered = self.forget_private_slot(id, (slot, Kind::of(frozen)));
            drop(guard);
            if registered {
                forget(id);
            }
            dir.sync_all()?;
        } else {
            // 未见提交点，只清理能由原始请求证明的初始重试代号。
            retire_retries(dir, Generation::initial(id), spec.sources.len())?;
        }
        // 上一步已清理提交点；若中途退出，原始请求仍可按冻结计划独立核对。
        remove_proved(dir, "request.json", request_stamp)
    }

    fn retire_commit(
        &self,
        (frozen, slot): (&dyn MemberPlan, Slot),
        (dir, id): (&File, TaskId),
        (file, spec): (&File, &DownloadSpec),
    ) -> io::Result<bool> {
        let transfer_stamp = Stamp::capture(file)?;
        let Some(record) = candidate(read_transfer(file, id, spec))? else {
            return Ok(false);
        };
        // 未结束或仍有待对账的发布不属于退役，不能抛弃其回执。
        if candidate(Self::check_member_owner((frozen, slot), &record))?.is_none()
            || record.phase.holds_destination()
            || record.publication.is_some() && record.phase != Phase::Completed
        {
            return Ok(false);
        }
        // 无法确权的正文原地保留，但真实存储故障必须抛出，不能丢下未处理的日志。
        candidate(self.retire_payload((frozen, slot.member), &record, spec))?;
        retire_logs(dir, &record, spec)?;
        // 日志和正文先处理，再解绑提交点；中途退出仍可重读原代。
        unlink_proved(dir, "transfer.json", transfer_stamp)
    }

    fn forget_private_slot(&self, id: TaskId, slot: (Slot, Kind)) -> bool {
        let mut index = super::super::task::locked(&self.journal.index);
        // 不借目录名解除碰巧同号的其他业务占用。
        if index.slots.get(&id) != Some(&slot) {
            return false;
        }
        index.slots.remove_entry(&id);
        index.fresh.remove_entry(&id);
        true
    }

    fn retire_payload(&self, (frozen, member): (&dyn MemberPlan, usize), record: &Record, spec: &DownloadSpec) -> io::Result<()> {
        // 从冻结计划逐级定位目标，并核对登记时保存的父目录对象。
        let parent = frozen.destination(member, false)?;
        if !storage_volume::matches(&parent, record.location.0)? {
            return Err(invalid("附件的原始目标目录已被替换"));
        }
        let target = reconcile::anchor(record)?;
        // 旧代与当前代分别用自己的目录和数据对象证明，不能共用路径猜测。
        if let Some(stage) = &record.retired {
            retire_stage(Stage::discard(&target, &stage.name, (stage.directory, stage.data)))?;
        }
        let Some(stage) = &record.stage else {
            return Ok(());
        };
        if record.phase != Phase::Completed {
            return retire_stage(Stage::discard(&target, &stage.name, (stage.directory, stage.data)));
        }
        self.remove_published_member((record, spec), &parent)?;
        // 即使已改写的附件必须保留，仍可回收已清空且身份匹配的暂存目录。
        retire_stage(Stage::sync_after_rename(&target, &stage.name, stage.directory))
    }

    fn remove_published_member(&self, (record, spec): (&Record, &DownloadSpec), parent: &File) -> io::Result<()> {
        let Some(file) = cache::open_record(parent, &record.location.1)? else {
            return Ok(());
        };
        let stamp = Stamp::capture(&file)?;
        // 核对发布内容后仍需重开叶名比对戳，防止删除移入的替代物。
        if !self.prove_member_publication((record, spec), &file, (stamp, true))? {
            return Ok(());
        }
        let name = record.location.1.to_str().ok_or_else(|| invalid("附件叶名无效"))?;
        remove_proved(parent, name, stamp).map(|_| ())
    }
}

fn inspect_request(file: &File, id: TaskId, (frozen, member): (&dyn MemberPlan, usize)) -> io::Result<Option<DownloadSpec>> {
    // 请求可比提交点活得更久，但必须能独立匹配父任务冻结的整份规格。
    let expected = frozen.spec(member)?.validated()?;
    let Some(spec) = candidate(request::inspect(file, id, expected.target.clone()))? else {
        return Ok(None);
    };
    let binding = candidate(check_request(&spec, &expected, false))?;
    Ok(binding.map(|()| spec))
}

fn retire_stage(result: io::Result<()>) -> io::Result<()> {
    // 暂存内有无归属的叶子时保留目录，不能递归清理。
    if !result.as_ref().is_err_and(|e| e.raw_os_error() == Some(libc::ENOTEMPTY)) {
        candidate(result)?;
    }
    Ok(())
}

fn read_transfer(file: &File, id: TaskId, spec: &DownloadSpec) -> io::Result<Record> {
    let record: Record = serde_json::from_reader(BufReader::new(file))?;
    record.validate(id)?;
    // 日志路径只用于交叉核对，不能取代请求中绑定的目标。
    if record.path != spec.target {
        return Err(invalid("退役附件的原始目标已换绑"));
    }
    Ok(record)
}

fn retire_logs(dir: &File, record: &Record, spec: &DownloadSpec) -> io::Result<()> {
    if record.stage.is_some() {
        let mut entries = Vec::new();
        ledger::inspect_leaves::<true>(dir, (record, spec), |name, file| {
            entries.push((name.to_owned(), Stamp::capture(file)?));
            Ok(())
        })?;
        // 先删回执再删布局；中途退出还可用现存布局核对剩余回执。
        for (name, stamp) in entries.into_iter().rev() {
            remove_proved(dir, &name, stamp)?;
        }
    }
    retire_retries(dir, record.key, spec.sources.len())
}

fn retire_retries(dir: &File, key: Generation, sources: usize) -> io::Result<()> {
    // 不按文件名盲删，只清理能解码并归于本任务的重试代号。
    retry::inspected_generations(dir, (key, sources), |name, file| remove_proved(dir, name, Stamp::capture(file)?).map(|_| ()))
}

fn remove_proved(dir: &File, name: &str, stamp: Stamp) -> io::Result<bool> {
    let removed = unlink_proved(dir, name, stamp)?;
    if removed {
        // 删除与目录同步都完成后才能报告这个叶子已退役。
        dir.sync_all()?;
    }
    Ok(removed)
}

fn unlink_proved(dir: &File, name: &str, stamp: Stamp) -> io::Result<bool> {
    // 无法确权与已不存在不同；前者保留，后者可以继续推进回收。
    match candidate(cache::open_record(dir, name.as_ref()))? {
        Some(Some(file)) if Stamp::capture(&file)? == stamp => match unlinkat(dir, name, AtFlags::empty()) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => (),
            Err(error) => return Err(error.into()),
        },
        Some(None) => (),
        _ => return Ok(false),
    }
    Ok(true)
}

fn remove_empty(parent: &File, name: &OsStr, dir: &File) -> io::Result<()> {
    // 仅移除实际打开且仍为空的目录，不递归处理未知叶子。
    match remove_held_dir(parent, name, dir) {
        Ok(()) => parent.sync_all(),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTEMPTY | libc::ENOENT)) => Ok(()),
        Err(e) => Err(e),
    }
}
