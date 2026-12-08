//! 取得服务独占锁后执行磁盘对账。仅余未完成字节的任务会重新进入网络队列。

use super::super::integrity::verify;
use super::game_members::RecoveredPlan;
use super::invalid;
use super::metadata::{Record, StoredStage};
use super::publication::inspect_publication;
use super::{
    Change, DownloadSpec, Generation, Index, Intent, Phase, Publication, RangeResume, ResumeFile, RetryState, Stage, Target,
    TransferJournal, request, version_jobs,
};
use crate::server::game_install::task_record::PARENT_BINDING_ERROR;
use std::{io, path::PathBuf};

/// 活动任务可能持有可复用文件，终态只保留快照与发布凭据。
pub(in super::super) struct Recovered {
    pub(in super::super) key: Generation,
    pub(in super::super) path: PathBuf,
    /// 冲突沿用占用键；可运行的任务则保留已核准的实时父目录身份。
    pub(in super::super) location: super::super::task::Destination,
    // 终态和无法证明原请求的条目只发布快照，不参与网络派发。
    pub(in super::super) spec: Option<DownloadSpec>,
    pub(in super::super) retries: RetryState,
    pub(in super::super) phase: Phase,
    pub(in super::super) network_paused: bool,
    pub(in super::super) stage: Option<Stage>,
    // 范围集合已用本地文件读回核对，网络引擎仍要重新验证远端表示。
    pub(in super::super) ranges: Option<RangeResume>,
    /// 已核实身份和长度的顺序正文。显式继续可直接校验此文件。
    pub(in super::super) sequential_eof: Option<u64>,
    pub(in super::super) publication: Option<Publication>,
    pub(in super::super) error: Option<String>,
}

impl TransferJournal {
    /// 恢复阶段无网络工人；先排除矛盾的占用记录，再分项对账。
    pub(in super::super) fn recover(&self) -> io::Result<Vec<Recovered>> {
        let (index, records) = Index::scan(&self.journal.root, self.journal.game_database.as_ref())?;
        *super::super::task::locked(&self.journal.index) = index;
        let mut plans = None;
        records.into_iter().map(|record| self.recover_task(record, &mut plans)).collect()
    }

    // 既成终态不重开网络；仅修复已经证实是旧设备号误判的游戏子任务。
    fn recover_task(&self, mut record: Record, plans: &mut Option<RecoveredPlan>) -> io::Result<Recovered> {
        // 先还原调用方约束，再决定磁盘上的数据是否可以继续使用。
        let mut recovered = Recovered {
            key: record.key,
            path: record.path.clone(),
            location: super::super::task::locked(&self.journal.index).location(&record),
            spec: None,
            retries: RetryState::default(),
            phase: record.phase,
            network_paused: false,
            stage: None,
            ranges: None,
            sequential_eof: None,
            publication: record.publication,
            error: record.error.clone(),
        };
        if !self.restore_retries(&mut recovered)? {
            return Ok(recovered);
        }
        let Some(spec) = self.recover_spec(&mut record, &mut recovered, plans)? else { return Ok(recovered) };
        self.reconcile_request(&record, &mut recovered, spec)?;
        Ok(recovered)
    }

    fn recover_spec(
        &self,
        record: &mut Record,
        recovered: &mut Recovered,
        plans: &mut Option<RecoveredPlan>,
    ) -> io::Result<Option<DownloadSpec>> {
        record.phase = recovered_phase(record, recovered.location.0.0)?;
        if record.phase.archived() {
            return Ok(None);
        }
        match self.restore_request(record, &recovered.retries, plans) {
            Ok(spec) => Ok(Some(spec)),
            Err(error) if damaged_request(&error) => self.conflict(recovered, error).map(|()| None),
            Err(error) => Err(error),
        }
    }

    fn reconcile_request(&self, record: &Record, recovered: &mut Recovered, spec: DownloadSpec) -> io::Result<()> {
        if record.phase != recovered.phase {
            self.reopen_conflict(record)?;
            recovered.phase = record.phase;
            recovered.error = None;
        }
        recovered.spec = Some(spec);
        if record.retired.is_some() {
            self.clear_retired(record.key)?;
        }
        self.reconcile_active(record, recovered)
    }

    fn reopen_conflict(&self, record: &Record) -> io::Result<()> {
        // 冲突阶段在索引中仍占用原目标；核验冻结请求后只恢复原阶段和意图。
        self.update(record.key, |saved| {
            if saved.phase != Phase::RecoveryConflict || saved.error.as_deref() != Some(PARENT_BINDING_ERROR) {
                return Err(invalid("等待重新对账的子任务状态已变"));
            }
            saved.phase = record.phase;
            saved.error = None;
            Ok(())
        })
    }

    /// 重试记录的结构损坏只隔离这一项；
    /// 已结束的任务既不重新联网，也不改写历史。
    fn restore_retries(&self, recovered: &mut Recovered) -> io::Result<bool> {
        let retries = match self.load_retry(recovered.key) {
            Ok(retries) => retries,
            Err(error) if damaged_request(&error) => {
                if !recovered.phase.archived() {
                    self.conflict(recovered, error)?;
                }
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        recovered.retries = retries;
        Ok(true)
    }

    // 不凭不完整的请求派工；业务持久控制要在决定离线发布或重新联网之前对齐。
    fn restore_request(&self, record: &mut Record, retries: &RetryState, plans: &mut Option<RecoveredPlan>) -> io::Result<DownloadSpec> {
        let dir = self.dir(record.key.task)?;
        let spec = request::load(&dir, record.key.task, record.path.clone())?;
        retries.validate(spec.sources.len())?;
        let intent = match self.slot(record.key.task) {
            Some(slot) => self.member_intent(slot, (record, &spec), plans)?,
            None => self.top_level_intent(&dir, record, &spec)?,
        };
        // 父暂停或重新排队都不能代替用户确认网络异常。取消仍然优先。
        let intent = match (record.intent, intent) {
            (Intent::NetworkPause, Intent::Run | Intent::Pause) => Intent::NetworkPause,
            (_, aligned) => aligned,
        };
        if record.intent != intent {
            self.update(record.key, |r| {
                r.intent = intent;
                Ok(())
            })?;
            record.intent = intent;
        }
        Ok(spec)
    }

    fn top_level_intent(&self, dir: &std::path::Path, record: &Record, spec: &DownloadSpec) -> io::Result<Intent> {
        if record.game.is_some() || record.job.is_none() && record.path.starts_with(&self.journal.root) {
            return Err(invalid("任务缓存中的传输缺少匹配的安装所有者"));
        }
        version_jobs::intent(dir, record, spec)
    }

    // 先固定目标父目录，确保任何后续写入都运用先前登记的占用键。
    fn reconcile_active(&self, record: &Record, result: &mut Recovered) -> io::Result<()> {
        let result_io = anchor(record);
        let target = match result_io {
            Ok(target) => target,
            Err(error) => return self.conflict(result, error),
        };
        let current = target.parent_identity()?;
        if result.location.0 != current {
            // 目标父路径可能在索引扫描后重新出现，占用须与核准的实时身份一致。
            result.location.0 = current;
            let mut index = super::super::task::locked(&self.journal.index);
            index.release(record);
            index.hold(record, result.location.clone())?;
        }
        // 发布意图优先于通常的恢复分支。此时可能已经改名。
        if record.phase == Phase::Publishing {
            return self.replay_publication(record, &target, result);
        }
        if record.intent == Intent::Cancel {
            // 上个进程已经退出，取消无需再等待旧工人，也不会清理任何文件。
            self.set_phase(record.key, Change { phase: Phase::Cancelled, intent: None, error: None })?;
            result.error = None;
            result.phase = Phase::Cancelled;
            return Ok(());
        }
        // 在派发任何新请求之前暴露被其他主体抢占的目标。
        if let Err(error) = target.vacant() {
            return self.conflict(result, error);
        }
        self.prepare_resume(record, &target, result)
    }

    // 首次创建尚未登记时不认领孤儿暂存。从空目录重新开始由调度器安排。
    fn prepare_resume(&self, record: &Record, target: &Target, output: &mut Recovered) -> io::Result<()> {
        let Some(spec) = &output.spec else {
            return self.conflict(output, invalid("缺少可恢复的原下载请求"));
        };
        // 本地文件或块布局不符时保留现场；无法操作日志的错误交给服务。
        match self.resume_files(record, (target, spec)) {
            Ok(files) => self.finish_resume((record, target), output, files),
            Err(error) if error.kind() == io::ErrorKind::Other => Err(error),
            Err(error) => self.conflict(output, error),
        }
    }

    // 暂停不触发离线发布，但需要保留核对通过的完整 EOF 供用户显式继续。
    fn finish_resume(
        &self,
        context: (&Record, &Target),
        output: &mut Recovered,
        files: (Option<Stage>, Option<RangeResume>),
    ) -> io::Result<()> {
        let (record, target) = context;
        let (stage, ranges) = files;
        let checked = sequential_eof(record.eof, stage.as_ref(), ranges.as_ref());
        let eof = match checked {
            Ok(eof) => eof,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                return self.conflict(output, error);
            }
            Err(error) => return Err(error),
        };
        // 用户意图跨进程生效。停机过程中保留的 Run 只重新排队一次。
        output.network_paused = record.intent == Intent::NetworkPause;
        let phase = if record.intent == Intent::Run { Phase::Queued } else { Phase::Paused };
        // 暂停的任务停止在可恢复状态，不因正文齐全而绕过已提交的控制。
        if let Some(ready) = complete_length(ranges.as_ref(), eof, phase).zip(stage.as_ref()) {
            return self.finish_offline(target, ready, output);
        }
        // 活动任务的暂态错误不跨重启，未确认的网络暂停原因则随同意图原样保存。
        if !output.network_paused {
            output.error = None;
        }
        self.set_phase(record.key, Change { phase, intent: None, error: output.error.as_deref() })?;
        output.phase = phase;
        output.stage = stage;
        output.ranges = ranges;
        output.sequential_eof = eof;
        Ok(())
    }

    // 仅验证日志登记的固定文件。没有已登记的数据时，保留尚未分配的状态。
    fn resume_files(&self, record: &Record, context: (&Target, &DownloadSpec)) -> io::Result<(Option<Stage>, Option<RangeResume>)> {
        let (target, spec) = context;
        let stage = reopen(target, record.stage.as_ref())?;
        let Some(file) = stage.as_ref().map(Stage::file) else {
            return Ok((None, None));
        };
        // 较慢的读回不持有日志锁，损坏块可定位时才撤销回执。
        let input = ResumeFile { file, manifest: spec.chunks.as_ref(), stop: &|| false };
        let ranges = self.resume(record.key, input)?;
        Ok((stage, ranges))
    }

    // 完整数据允许在离线启动时校验、同步并重放原本将执行的发布。
    fn finish_offline(&self, target: &Target, ready: (u64, &Stage), output: &mut Recovered) -> io::Result<()> {
        let (length, stage) = ready;
        let spec = output.spec.as_ref().ok_or_else(|| invalid("未保存下载请求"))?;
        if length != stage.file().metadata()?.len() {
            return self.conflict(output, invalid("完整正文的暂存长度不满足持久记录"));
        }
        self.set_phase(output.key, Change { phase: Phase::Verifying, intent: None, error: None })?;
        // 外部摘要冲突确定为任务失败，存储错误仍交上层。
        let (digest, integrity) = match verify(stage.file(), spec, &|| false) {
            Ok(result) => result,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                self.set_phase(output.key, Change { phase: Phase::Failed, intent: None, error: Some("暂存完整性校验失败") })?;
                output.phase = Phase::Failed;
                output.error = Some("暂存完整性校验失败".into());
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let publication = Publication { length, digest, integrity };
        self.prepare_publication(output.key, stage, publication)?;
        // 发布或目录同步失败时仍保留 Publishing，留下重新对账的依据。
        stage.publish(target)?;
        self.remember_member(output.key.task, stage.file())?;
        self.mark_published(output, publication)
    }

    // 两处名字和摘要一起核对，优先识别改名是否已经在上次实现。
    fn replay_publication(&self, record: &Record, target: &Target, output: &mut Recovered) -> io::Result<()> {
        let Some((stage_info, publication)) = record.stage.as_ref().zip(record.publication) else {
            return self.conflict(output, invalid("发布意图缺少暂存身份或摘要"));
        };
        // 识别现场和对现场做操作分别处理，避免把暂时同步失败移成永久冲突。
        let placement = inspect_publication(target, stage_info, publication);
        match placement {
            Ok(Some(stage)) => {
                stage.publish(target)?;
                self.mark_published(output, publication)
            }
            Ok(None) => self.finish_renamed((target, stage_info), (output, publication)),
            Err(error) => self.conflict(output, error),
        }
    }

    // 身份矛盾只影响此任务。真实同步失败保留 Publishing，以便下次重试。
    fn finish_renamed(&self, placement: (&Target, &StoredStage), state: (&mut Recovered, Publication)) -> io::Result<()> {
        let (target, stage) = placement;
        let (output, publication) = state;
        match Stage::sync_after_rename(target, &stage.name, stage.directory) {
            Ok(()) => self.mark_published(output, publication),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => self.conflict(output, error),
            Err(error) => Err(error),
        }
    }

    // 只有磁盘步骤都成功后才释放目标占用；重复处理同一记录结果一致。
    fn mark_published(&self, output: &mut Recovered, publication: Publication) -> io::Result<()> {
        self.complete_publication(output.key)?;
        output.phase = Phase::Completed;
        output.publication = Some(publication);
        output.error = None;
        Ok(())
    }

    // 错误文本描述本地对象，不包含实际下载 URL 和查询部分。
    fn conflict(&self, output: &mut Recovered, reason: io::Error) -> io::Result<()> {
        let reason = reason.to_string();
        self.flag_conflict(output.key, &reason)?;
        output.phase = Phase::RecoveryConflict;
        output.error = Some(reason);
        Ok(())
    }
}

fn recovered_phase(record: &Record, occupied_device: u64) -> io::Result<Phase> {
    if record.phase != Phase::RecoveryConflict
        || record.error.as_deref() != Some(PARENT_BINDING_ERROR)
        || record.location.0.0 == occupied_device
        || record.game.as_ref().is_none_or(|owner| owner.kind() != Default::default())
    {
        return Ok(record.phase);
    }
    // 卷见证还不能替代 inode；正常恢复仍须校验冻结计划和目标。
    let target = Target::anchor(&record.path)?;
    if !target.matches_location(&record.location)? {
        return Ok(record.phase);
    }
    // 旧宿主覆盖了阶段，但没有覆盖发布屏障或用户意图。
    Ok(if record.publication.is_some() { Phase::Publishing } else { Phase::Paused })
}

// 重启后路径解析只产生候选，仍须核对原目录 inode 以及设备归属。
pub(super) fn anchor(record: &Record) -> io::Result<Target> {
    let target = Target::anchor(&record.path)?;
    if !target.matches_location(&record.location)? {
        return Err(invalid("目标父目录身份已变化"));
    }
    Ok(target)
}

// 暂存缺省表示这代尚未分配文件。记录存在但数据缺失不是相同情形。
fn reopen(target: &Target, stored: Option<&StoredStage>) -> io::Result<Option<Stage>> {
    stored.map(|item| Stage::reopen(target, &item.name, (item.directory, item.data))).transpose()
}

fn damaged_request(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof)
}

/// Range 有独立确认集。顺序 EOF 只有在已登记的固定文件也满足长度时才成立。
fn sequential_eof(eof: Option<u64>, stage: Option<&Stage>, ranges: Option<&RangeResume>) -> io::Result<Option<u64>> {
    let Some((length, stage)) = eof.filter(|_| ranges.is_none()).zip(stage) else {
        return Ok(None);
    };
    if stage.file().metadata()?.len() != length {
        return Err(invalid("顺序正文的暂存长度与已提交的 EOF 不同"));
    }
    Ok(Some(length))
}

fn complete_length(ranges: Option<&RangeResume>, eof: Option<u64>, phase: Phase) -> Option<u64> {
    if phase != Phase::Queued {
        return None;
    }
    let Some(ranges) = ranges else {
        return eof;
    };
    // Range 任务只有连续覆盖整文件时可离线发布，顺序 EOF 不能遮盖已撤销的确认块。
    let end = ranges.confirmed.iter().try_fold(0, |next, range| (range.start == next).then_some(range.end));
    end.filter(|&n| n == ranges.layout.length)
}
