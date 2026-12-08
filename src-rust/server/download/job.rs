//! 下载线程串行接收各连接的完整块，控制线程始终可以独立取得任务状态。

use super::integrity;
use super::persistence::RunJournal;
use super::recovery::{Block, Publication, ResumeFile, TransferJournal};
use super::storage::{Stage, Target};
use super::task::{Task, locked};
use super::transport::{Client, RangeResume, Representation, Sink, TransferError, TransferOptions, TransferRequest};
use super::{DownloadError, Integrity, Phase};
use std::{collections::BTreeMap, io};

/// 暂存和整块账本在暂停时由任务持有。写权限只在当前工人所有的借用期间有效。
#[derive(Default)]
pub(super) struct Saved {
    // 同一时间只有一个活动工人组能引用此文件。
    stage: Option<Stage>,
    // 只有服务器的有效表示能为分块合并提供身份。
    representation: Option<Representation>,
    // 键和值都是字节偏移，值为不包含的结束位置。
    confirmed: BTreeMap<u64, u64>,
    count: u64,
    // 顺序流只有收到完整 EOF 且数据同步并登记后才能离线继续最终校验。
    sequential_eof: Option<u64>,
}

impl Saved {
    // 暂存分配失败会向上游返回实际错误，后续操作不能自行打开一个替代目标。
    // 活动阶段不能从未知路径重新打开输出文件。
    fn stage(&self) -> io::Result<&Stage> {
        self.stage.as_ref().ok_or_else(|| io::Error::other("下载暂存尚未建立"))
    }

    /// 一个新的内容代使用独立 inode，旧数据不会成为新响应的尾部。
    fn fresh(&mut self, target: &Target, journal: RunJournal<'_>) -> io::Result<()> {
        let stage = Stage::allocate(target)?;
        // 新身份持久登记完成前保留旧内存代，不会向新文件派工。
        journal.bind(&stage)?;
        *self = Self { stage: Some(stage), ..Self::default() };
        Ok(())
    }

    // 每次恢复重建集合及累计字节，旧统计不能累加到另一次恢复。
    fn restore(&mut self, resumed: Option<RangeResume>) {
        // 从已对账的已提交行重新估算进度。磁盘上的其他字节不产生确认。
        self.representation = resumed.as_ref().map(|saved| saved.representation.clone());
        self.confirmed = resumed.into_iter().flat_map(|saved| saved.confirmed).collect();
        self.count = self.confirmed.iter().map(|(start, end)| end - start).sum();
    }

    /// 进程重开只接管日志登记的句柄及已对账确认集合。
    pub(super) fn recovered(
        stage: Option<Stage>,
        ranges: Option<super::recovery::RangeResume>,
        sequential_eof: Option<u64>,
    ) -> io::Result<Self> {
        let mut saved = Self { stage, sequential_eof, ..Self::default() };
        let resumed = ranges.map(super::persistence::transport_resume).transpose()?;
        saved.restore(resumed);
        Ok(saved)
    }

    // 只向网络层声明已经实际同步的、可由范围重新定位的数据。
    fn resume(&self) -> Option<RangeResume> {
        let repr = self.representation.as_ref()?;
        if !repr.ranges || self.confirmed.is_empty() {
            return None;
        }
        Some(RangeResume { representation: repr.clone(), confirmed: self.confirmed.iter().map(|(&a, &b)| (a, b)).collect() })
    }

    /// 分块下载的恢复始终重新检查分块账本，顺序流用同步过的 EOF 进入最终校验。
    fn record_eof(&mut self, journal: RunJournal<'_>, length: u64) -> io::Result<()> {
        if self.representation.as_ref().is_some_and(|r| !r.ranges) {
            journal.record_eof(self.stage()?.file(), length)?;
            self.sequential_eof = Some(length);
        }
        Ok(())
    }
}

struct Output<'a> {
    task: &'a Task,
    target: &'a Target,
    saved: &'a mut Saved,
    journal: RunJournal<'a>,
}

impl Output<'_> {
    /// 取得事务回执后再改变内存统计。数据写入、同步、提交的顺序不能交换。
    fn confirm_block(&mut self, offset: u64, bytes: &[u8], end: u64) -> io::Result<()> {
        let stage = self.saved.stage()?;
        // 回执提交成功后才证明该块可以跳过，复核相同回执不增加确认量。
        if self.journal.checkpoint(stage.file(), Block { offset, bytes })? {
            self.saved.confirmed.insert(offset, end);
            self.saved.count += bytes.len() as u64;
            self.task.record_coverage(self.saved.representation.as_ref().and_then(|r| r.length), self.saved.count);
        }
        Ok(())
    }

    /// 只有当前代、未确认且不越出预期文件的区间能够写入；先验证再触碰磁盘。
    fn check_span(&self, offset: u64, size: usize) -> io::Result<u64> {
        let end = offset.checked_add(size as u64).ok_or(io::ErrorKind::InvalidData)?;
        if end > self.task.spec.expected_length.unwrap_or(i64::MAX as u64) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "正文超过任务长度"));
        }
        // 已确认的整块不能被后来重复的回执覆盖。
        if self.saved.confirmed.contains_key(&offset) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "分段重复交付已确认的数据"));
        }
        Ok(end)
    }
}

impl Sink for Output<'_> {
    fn begin(&mut self, repr: &Representation) -> io::Result<()> {
        self.task.entering(Phase::Downloading, self.journal)?;
        let storage_length = check_remote_length(repr.length, self.task.spec.expected_length)?;
        // 可用空间查询也扣除从本代已验证的数据，避免恢复时要求整份文件的空闲空间。
        self.target.check_space(storage_length.unwrap_or(0).saturating_sub(self.saved.count))?;
        self.task.record_coverage(storage_length, self.saved.count);
        self.journal.begin(repr, self.task.spec.chunks.as_ref())?;
        self.saved.representation = Some(repr.clone());
        Ok(())
    }

    // 校验边界后向固定 FD 定位写入；不接收旧代工人的原始字节。
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let end = self.check_span(offset, bytes.len())?;
        let ranged = self.saved.representation.as_ref().is_some_and(|r| r.ranges);
        if ranged {
            integrity::verify_chunk(&self.task.spec, offset, bytes)?;
        }
        let stage = self.saved.stage()?;
        // 未知长度的顺序流只能按实际交付量复核普通用户的剩余可用空间。
        if self.saved.representation.as_ref().is_some_and(|r| r.length.is_none()) {
            self.target.check_space(bytes.len() as u64)?;
        }
        stage.write_at(offset, bytes)?;
        self.task.wrote(bytes.len() as u64);
        if !ranged {
            self.task.staged(end);
            return Ok(());
        }
        self.confirm_block(offset, bytes, end)
    }

    // 以前的写入者已经由传输层全部回收，这里才允许换代。
    fn restart(&mut self) -> io::Result<()> {
        self.saved.fresh(self.target, self.journal)?;
        self.task.record_coverage(self.task.spec.expected_length, 0);
        Ok(())
    }

    fn resume(&self) -> Option<RangeResume> {
        self.saved.resume()
    }
}

fn check_remote_length(actual: Option<u64>, expected: Option<u64>) -> io::Result<Option<u64>> {
    if let (Some(length), Some(required)) = (actual, expected)
        && length != required
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "远端长度与调用方预期不同"));
    }
    Ok(actual.or(expected))
}

/// 结构化区分停止、本地磁盘失败和来源失败，来源文本已在 HTTP 层脱敏。
impl From<TransferError> for DownloadError {
    fn from(error: TransferError) -> Self {
        match error {
            TransferError::Write(cause) => Self::Io(cause),
            TransferError::Backoff(wait) => Self::Backoff {
                until: wait.until,
                reason: wait.cause.map_or_else(|| "来源仍在冷却".into(), |cause| cause.to_string()),
            },
            TransferError::Stopped => Self::Io(io::ErrorKind::Interrupted.into()),
            cause => Self::source_failure(cause),
        }
    }
}

impl DownloadError {
    // 控制与本地错误分流后才判断网络原因；永久来源失败仍保留其脱敏诊断。
    fn source_failure(cause: TransferError) -> Self {
        if cause.recoverable() { Self::NetworkPaused(format!("{cause}，已暂停")) } else { Self::Transport(cause.to_string()) }
    }
}

pub(super) fn run_task(
    client: &Client,
    task: &Task,
    run: (u16, &(dyn Fn() -> bool + Sync), &TransferJournal),
) -> Result<(u64, Integrity), DownloadError> {
    let (lanes, closing, store) = run;
    let journal = task.journal(store);
    let stop = || closing() || task.interrupted();
    // 目的路径恢复后仍以提交时的父目录与叶名为准。
    let target = Target::anchor(&task.spec.target)?;
    if target.location()? != task.destination {
        return Err(io::Error::other("提交时的目标目录已被替换").into());
    }
    // 控制状态和数据账本分别加锁，因此慢速传输时仍可立即变更意图。
    let mut saved = locked(&task.saved);
    if let Some(length) = saved.sequential_eof {
        return finish(task, &target, (&saved, length, &stop, journal));
    }
    resume_or_allocate(&mut saved, (&target, journal), (task.spec.chunks.as_ref(), &stop))?;
    let mut output = Output { task, target: &target, saved: &mut saved, journal };
    let options = TransferOptions { lanes: lanes.into(), ..Default::default() };
    let request = TransferRequest {
        sources: &task.spec.sources,
        chunks: task.spec.chunks.as_ref(),
        expected_length: task.spec.expected_length,
        source_range: task.spec.source_range,
        options: &options,
        retry: &task.retry,
        limiter: Some(&task.limiter),
        observer: Some(&|event| task.traffic(event)),
    };
    // 单次调度已获得 lanes 个全局连接槽，所有 Range 受同一停止谓词控制。
    let length = client.transfer(request, &mut output, &stop)?;
    // 同步并登记完整正文后才响应临界区间内到达的暂停。重启可据此离线校验。
    saved.record_eof(journal, length)?;
    task.retry.confirm_eof()?;
    if stop() {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    finish(task, &target, (&saved, length, &stop, journal))
}

fn resume_or_allocate(
    saved: &mut Saved,
    storage: (&Target, RunJournal<'_>),
    verification: (Option<&super::ChunkManifest>, &dyn Fn() -> bool),
) -> io::Result<()> {
    if let Some(file) = saved.stage.as_ref().map(Stage::file) {
        // 持久确认的块也可能在暂停期间被修改，交给网络前重新读回验证。
        let confirmed = storage.1.resume(ResumeFile { file, manifest: verification.0, stop: verification.1 })?;
        saved.restore(confirmed);
    }
    // 仅未损坏的已确认块可以进入下一次网络请求。
    if saved.resume().is_some() {
        return Ok(());
    }
    saved.fresh(storage.0, storage.1)
}

fn finish(
    task: &Task,
    target: &Target,
    result: (&Saved, u64, &dyn Fn() -> bool, RunJournal<'_>),
) -> Result<(u64, Integrity), DownloadError> {
    let (saved, length, stop, journal) = result;
    // 发布前再次执行长度核对，包括未知长度顺序流的最终文件尺寸。
    task.entering(Phase::Verifying, journal)?;
    let stage = saved.stage()?;
    let (publication, synced) = final_proof(stage, &task.spec, (length, stop)).map_err(DownloadError::verification)?;
    // 同步之后再竞争发布状态。迟到的暂停或取消会失去文件写权，保持原持久意图。
    if stop() {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    task.start_publication(journal, synced)?;
    stage.publish(target)?;
    // 两处目录同步成功后才释放目标占用。失败仍留原发布意图。
    journal.complete_publication(stage.file())?;
    Ok((length, publication.integrity))
}

/// 完整正文在原暂存 FD 上重新校验并同步，随后只需短事务登记其发布凭据。
fn final_proof(
    stage: &Stage,
    spec: &super::DownloadSpec,
    completed: (u64, &dyn Fn() -> bool),
) -> io::Result<(Publication, super::recovery::PreparedPublication)> {
    let (length, stop) = completed;
    if spec.expected_length.unwrap_or(length) != length || stage.file().metadata()?.len() != length {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "下载结束长度不符"));
    }
    let (digest, integrity) = integrity::verify(stage.file(), spec, stop)?;
    let proof = Publication { length, digest, integrity };
    Ok((proof, proof.sync(stage)?))
}
