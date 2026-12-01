//! 私有成员授权包含父日志、完整计划摘要、成员序号和定位到的父目录身份。

use super::{
    DownloadSpec, Frozen, Intent, MemberPlan, Phase, Record, Slot, Stamp, Target, TaskId, TransferJournal, identity, invalid, lock,
    occupied, request,
};
use crate::server::{
    download::Integrity,
    game_install::{ExternalUpdateMedia, transfer::Disposition},
    migoto::downloads::Frozen as Migoto,
};
use std::{fs::File, io};

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Owner {
    pub slot: Slot,
    digest: String,
    // 旧游戏日志没有此字段；序列化时继续省略其默认值。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) migoto: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    external_update: bool,
}

// 内存索引也须隔离业务；不能只因编号相同就暂停或继续另一种父任务。
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) struct Kind {
    pub migoto: bool,
    external_update: bool,
}

impl Owner {
    pub(super) fn kind(&self) -> Kind {
        Kind { migoto: self.migoto, external_update: self.external_update }
    }
}

impl Kind {
    pub(super) fn of(plan: &dyn MemberPlan) -> Self {
        Self { migoto: plan.is_migoto(), external_update: plan.is_external_update() }
    }
}

// 同一缓存根混有不同父日志，不能用另一业务的解析器替代原计划。
pub(super) enum RecoveredPlan {
    Game(Frozen),
    Migoto(Migoto),
    Update(Box<ExternalUpdateMedia>),
}

impl RecoveredPlan {
    fn load(root: &std::path::Path, parent: i64, owner: &Owner) -> io::Result<Self> {
        let loaded = match (owner.migoto, owner.external_update) {
            (false, false) => Frozen::load(root, parent).map(Self::Game),
            (true, false) => Migoto::load(root, parent).map(Self::Migoto),
            (false, true) => ExternalUpdateMedia::recover(root, parent).map(|media| Self::Update(Box::new(media))),
            (true, true) => Err(invalid("子传输归属类别冲突")),
        };
        // 父凭据不能恢复时由对账层隔离该成员。
        loaded.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn plan(&self) -> &dyn MemberPlan {
        match self {
            Self::Game(plan) => plan,
            Self::Migoto(plan) => plan,
            Self::Update(plan) => plan.as_ref(),
        }
    }
}

impl TransferJournal {
    // 新代已写入提交点才清理旧暂存，不能反向用旧暂存续传新代。
    pub(super) fn clear_retired(&self, key: super::Generation) -> io::Result<()> {
        self.update(key, |record| {
            let old = record.retired.as_ref().ok_or_else(|| invalid("旧暂存凭据缺失"))?;
            let target = Target::anchor(&record.path)?;
            if target.location()? != record.location || record.game.is_none() {
                return Err(invalid("旧暂存父目录已被替换"));
            }
            // 删除失败时仍保留回执供恢复重试，不遗忘旧文件身份。
            super::Stage::discard(&target, &old.name, (old.directory, old.data))?;
            record.retired = None;
            Ok(())
        })
    }
    // 启动控制只枚举拥有相同父号的日志。
    // 即使父日志损坏，不能借相邻编号控制别的传输。
    pub(in super::super) fn registered_members(&self, frozen: &dyn MemberPlan) -> io::Result<Vec<usize>> {
        if frozen.root() != self.journal.root {
            return Err(invalid("内部传输不属于当前缓存根"));
        }
        let index = super::super::task::locked(&self.journal.index);
        let mut members = Vec::new();
        let expected = Kind::of(frozen);
        for (&id, &(slot, kind)) in &index.slots {
            if slot.parent != frozen.parent() {
                continue;
            }
            // 先确认业务类别和冻结范围，再向控制方返回成员序号。
            if kind != expected || frozen.id_at(slot.member)? != id {
                return Err(invalid("内部传输日志编号与父范围不符"));
            }
            members.push(slot.member);
        }
        Ok(members)
    }
    pub(in super::super) fn reserve_member(
        &self,
        source: (&dyn MemberPlan, usize),
        target: &Target,
        spec: &DownloadSpec,
    ) -> io::Result<TaskId> {
        let (frozen, member) = source;
        // 与普通下载使用同一把预留锁，别名目录不能绕过叶名互斥。
        let _registration = lock(&self.journal.reservations)?;
        if frozen.root() != self.journal.root || frozen.disposition()? != Disposition::Run {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "父任务不允许派发私有成员"));
        }
        let task = frozen.id_at(member)?;
        let slot = Slot { parent: frozen.parent(), member };
        // 私有编号和目标占用是不同约束，目标空闲不能覆盖旧成员日志。
        if self.slot(task).is_some() || self.active_target(target)?.is_some() {
            return Err(occupied());
        }
        // 不按用户传的绝对路径寻址；正文树的每一级都必须是原卷上的受控目录。
        if target.location()?.0 != identity(&frozen.destination(member, false)?)? || spec.target != target.path() {
            return Err(invalid("私有资源父目录已换绑"));
        }
        target.vacant()?;
        // 来源策略随所有权一起持久化，重启复用相同的逐跳检查。
        let owner =
            Owner { slot, digest: frozen.digest().into(), migoto: frozen.is_migoto(), external_update: frozen.is_external_update() };
        self.commit_reservation(task, (target, spec), (None, Some(owner)))
    }

    pub(super) fn check_member(source: (&dyn MemberPlan, Slot), record: &Record, spec: &DownloadSpec) -> io::Result<()> {
        Self::check_member_owner(source, record)?;
        let (frozen, slot) = source;
        // 比较规范化后的计划，不能让磁盘请求放宽已经冻结的字段。
        let expected = frozen.spec(slot.member)?.validated()?;
        if record.path != expected.target {
            return Err(invalid("子传输冻结的目标不符"));
        }
        check_request(spec, &expected, !frozen.is_migoto() && !frozen.is_external_update())
    }

    pub(super) fn check_member_owner(source: (&dyn MemberPlan, Slot), record: &Record) -> io::Result<()> {
        let (frozen, slot) = source;
        // 同时比对父、私有编号及摘要；独占的目录名本身并不授权派工。
        let owner = record.game.as_ref().ok_or_else(|| invalid("子传输缺少父计划凭据"))?;
        if owner.slot != slot
            || owner.digest != frozen.digest()
            || owner.kind() != Kind::of(frozen)
            || record.job.is_some()
            || frozen.parent() != slot.parent
            || frozen.id_at(slot.member)? != record.key.task
        {
            return Err(invalid("子传输冻结的编号、目标、来源或摘要不符"));
        }
        Ok(())
    }

    pub(super) fn member_intent(
        &self,
        slot: Slot,
        input: (&Record, &DownloadSpec),
        plans: &mut Option<RecoveredPlan>,
    ) -> io::Result<Intent> {
        let (record, spec) = input;
        // 同一父任务的日志连续枚举，复用已经验证的整份计划，避免二次方开销。
        // 索引阶段已跳过归档父任务；这一条仍须核对原计划及目录。
        // 成员属于父计划而非公共下载；父凭据损坏只隔离这条私有传输。
        let owner = record.game.as_ref().ok_or_else(|| invalid("子传输缺少父计划凭据"))?;
        if plans.as_ref().is_none_or(|p| {
            let plan = p.plan();
            plan.parent() != slot.parent || Kind::of(plan) != owner.kind()
        }) {
            *plans = Some(RecoveredPlan::load(&self.journal.root, slot.parent, owner)?);
        }
        let frozen = plans.as_ref().expect("已固定父计划").plan();
        Self::check_member((frozen, slot), record, spec)?;
        let parent = frozen.destination(slot.member, false).map_err(|_| invalid("子传输原始父目录不可用"))?;
        if identity(&parent)? != record.location.0 {
            return Err(invalid("子传输父目录已被替换"));
        }
        // 发布已过屏障时只能对账文件，后到的取消不回滚 rename。
        if record.phase == Phase::Publishing {
            return Ok(record.intent);
        }
        restored_intent(frozen, record.intent)
    }

    pub(in super::super) fn remember_member(&self, id: TaskId, file: &File) -> io::Result<()> {
        if self.is_member(id) {
            // 只在持有原暂存 FD 的本轮工人中生成快速证明，不从恢复记录推断。
            let stamp = Stamp::capture(file)?;
            super::super::task::locked(&self.journal.index).fresh.insert(id, stamp);
        }
        Ok(())
    }

    // false 表示需重读已登记的同一文件；
    // 缺少完成回执或绑定不符绝不靠重算摘要冒领。
    pub(in super::super) fn member_proof(&self, frozen: &dyn MemberPlan, member: usize, file: &File) -> io::Result<bool> {
        if frozen.root() != self.journal.root {
            return Err(invalid("内部传输不属于当前缓存根"));
        }
        let id = frozen.id_at(member)?;
        let slot = self.slot(id).ok_or_else(|| invalid("私有成员没有传输日志"))?;
        let dir = self.dir(id)?;
        // 成员槽只用于定位，仍要核对完整提交点和独立请求。
        let record = Record::load_committed(&dir, id)?.ok_or_else(|| invalid("私有成员缺少提交点"))?;
        let spec = request::load(&dir, id, record.path.clone())?;
        Self::check_member((frozen, slot), &record, &spec)?;
        if record.phase != Phase::Completed {
            return Err(invalid("私有成员尚未提交发布"));
        }
        self.prove_member_publication((&record, &spec), file, (Stamp::capture(file)?, false))
    }

    pub(super) fn prove_member_publication(
        &self,
        input: (&Record, &DownloadSpec),
        file: &File,
        (stamp, retire): (Stamp, bool),
    ) -> io::Result<bool> {
        let id = input.0.key.task;
        let publication = check_publication(input, file)?;
        // 缓存戳必须与这次打开的文件一致，不能只按任务号复用。
        if super::super::task::locked(&self.journal.index).fresh.get(&id) == Some(&stamp) {
            return Ok(true);
        }
        if !retire && !input.0.game.as_ref().is_some_and(|owner| owner.migoto) {
            return Ok(false);
        }
        // 退役与旧附件都以原 inode 和发布时的本地摘要确认正文仍属于本次发布。
        publication.verify(file)?;
        if Stamp::capture(file)? != stamp {
            return Err(invalid("附件在发布复核期间被改写"));
        }
        // 启动可能已跳过归档父任务；此时验证正文也不能复活索引项。
        let mut index = super::super::task::locked(&self.journal.index);
        if index.slots.contains_key(&id) {
            index.fresh.insert(id, stamp);
        }
        Ok(true)
    }
}

// 限速和分块不能从私有日志注入，即使其他字段仍与父计划一致。
pub(super) fn check_request(actual: &DownloadSpec, expected: &DownloadSpec, legacy_connections: bool) -> io::Result<()> {
    if actual.target != expected.target
        || actual.sources != expected.sources
        || actual.expected_length != expected.expected_length
        || actual.sha256 != expected.sha256
        || actual.md5 != expected.md5
        || actual.chunks.is_some()
        || actual.bytes_per_second.is_some()
    {
        return Err(invalid("子传输冻结的目标、来源或摘要不符"));
    }
    // 仅旧游戏请求可能未固定连接数，其已确认的 Range 仍可续传。
    if !(legacy_connections && actual.connections.is_none()) && actual.connections != expected.connections {
        return Err(invalid("子传输的连接数与冻结计划不符"));
    }
    Ok(())
}

// 父窗口先查看全组的网络暂停，再恢复普通暂停的兄弟；
// 独立调度器启动时不能提前联网。
fn restored_intent(frozen: &dyn MemberPlan, previous: Intent) -> io::Result<Intent> {
    let disposition = frozen.disposition()?;
    if disposition == Disposition::Cancel || previous == Intent::Cancel {
        return Ok(Intent::Cancel);
    }
    Ok(Intent::Pause)
}

pub(super) fn check_publication((record, spec): (&Record, &DownloadSpec), file: &File) -> io::Result<super::Publication> {
    let p = record.publication.ok_or_else(|| invalid("私有成员没有发布凭据"))?;
    // MD5 只能通过已验证快照确认，不会写入保存本地 SHA-256 的 digest。
    let unverified = record.game.as_ref().is_some_and(|owner| owner.migoto) && spec.sha256.is_none() && spec.md5.is_none();
    // 无上游摘要的导入器只证明本地字节未改动，不证明内容来源。
    let integrity = if unverified { Integrity::Unverified } else { Integrity::Verified };
    let matches_request =
        Some(p.length) == spec.expected_length && p.integrity == integrity && spec.sha256.is_none_or(|hash| hash == p.digest);
    // 同长度的替代物不能冒领已有发布记录，即使内容和原件完全相同。
    if record.stage.as_ref().map(|s| s.data) != Some(identity(file)?) || !matches_request {
        return Err(invalid("私有成员不是本次发布的对象"));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_member_owner_remains_wire_compatible() -> serde_json::Result<()> {
        let legacy = serde_json::json!({"slot": {"parent": 1, "member": 0}, "digest": "fixture"});
        let owner: Owner = serde_json::from_value(legacy.clone())?;
        assert!(!owner.migoto);
        assert_eq!(serde_json::to_value(owner)?, legacy);
        Ok(())
    }
}
