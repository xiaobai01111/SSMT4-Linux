//! 父任务可以有许多传输，显示阶段还跨越解包和发布。只在父目录保存一份摘要，
//! 不把它放入任一成员的断点账本，也不以它决定下一步派工。

use super::{Record, Service, Slot, Stage, invalid, task_cache};
use crate::server::{
    filesystem::{FileMark, leaf_mark, stage_metadata, write_new_at},
    game_install::progress::InstallProgress,
    task_progress::Frame,
};
use rustix::fs::{RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, BufReader, Read, Write},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(in crate::server::game_install) const NAME: &str = "game-progress.json";
pub(super) const LIMIT: usize = 4 * 1024 * 1024;

// 读不到不代表原名可用。每个活跃父号只保存本轮核对过的文件印记。
pub(super) enum Destination {
    Missing,
    Owned(FileMark),
    Blocked,
}

// 发布时在同一把锁内取出内存摘要和退役印记，交给锁外的结算事务。
// 两者可以独立缺失。显示文件写失败不影响安装登记，也不授权清理同名替代物。
pub(in crate::server::game_install) struct Publication {
    pub(in crate::server::game_install) stages: Vec<Stage>,
    pub(super) mark: Option<FileMark>,
}

impl Service {
    pub(super) fn publication(&self, id: i64) -> io::Result<Publication> {
        let state = self.lock()?;
        let slot = state.slot(id)?;
        if slot.record.phase != "publishing" {
            return Err(invalid());
        }
        let mark = match &slot.snapshot_file {
            Destination::Owned(mark) => Some(mark.clone()),
            _ => None,
        };
        Ok(Publication { stages: slot.stages.clone(), mark })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot<T> {
    id: i64,
    directory: [u8; 16],
    plan_sha256: Option<String>,
    stages: T,
}

// 限制接受的阶段和计量值，文件中的终态不能混入永久回执。冻结前的阶段没有总量。
fn check(stage: &Stage, record: &Record) -> io::Result<()> {
    record.check_stage(&stage.phase, stage.total.is_some())?;
    if stage.terminal()
        || !stage.received.is_some_and(|n| (0..=stage.total.unwrap_or(0)).contains(&n))
        || stage.total.is_some_and(|n| n < 0 || u64::try_from(n).ok() != record.total)
    {
        return Err(invalid());
    }
    // 类型检查与 Vue 使用同一套计量定义。子阶段仅在实际会产生安装计量的阶段有效。
    if let Some(value) = &stage.progress {
        let _: InstallProgress = serde_json::from_value(value.clone())?;
        if value["stage"] != stage.stage || !matches!(stage.phase.as_str(), "downloading" | "verifying" | "extracting") {
            return Err(invalid());
        }
    } else if !stage.stage.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn read_snapshot(dir: &File, record: &Record) -> io::Result<Option<(File, FileMark, Vec<Stage>)>> {
    let Some(file) = task_cache::open_record(dir, NAME.as_ref())? else { return Ok(None) };
    // 每个阶段只占一帧，异常大或读取途中增长的旁路文件不能耗尽恢复进程的内存。
    let mark = FileMark::capture(&file)?;
    if file.metadata()?.len() > LIMIT as u64 {
        return Err(invalid());
    }
    // 盘点和启动恢复共用以下检查，避免把启动时拒绝的文件列为本任务的缓存。
    let saved: Snapshot<Vec<Stage>> = serde_json::from_reader(BufReader::new((&file).take(LIMIT as u64)))?;
    if saved.id != record.id || saved.directory != record.directory || saved.plan_sha256 != record.plan_sha256 {
        return Err(invalid());
    }
    for stage in &saved.stages {
        check(stage, record)?;
    }
    if FileMark::capture(&file)? != mark {
        return Err(invalid());
    }
    Ok(Some((file, mark, saved.stages)))
}

// 快照缺失或不可读都不阻断结算和恢复。只把读取并核对过的同一文件交给退役清单。
pub(super) fn load(dir: &File, record: &Record) -> (Destination, Vec<Stage>) {
    match read_snapshot(dir, record) {
        Ok(Some((_, mark, stages))) => (Destination::Owned(mark), stages),
        Ok(None) => (Destination::Missing, Vec::new()),
        Err(error) => {
            crate::logging::business::recovery("game_install", Some(record.id), &error.to_string());
            (Destination::Blocked, Vec::new())
        }
    }
}

impl Slot {
    pub(super) fn initial_bytes(&self, confirmed: impl FnOnce() -> io::Result<u64>) -> u64 {
        // 取消时，传输器已可封存子任务，归档的零字节不能抹掉父头记录的停止读数。
        let record = &self.record;
        if !matches!(record.phase.as_str(), "queued" | "downloading" | "pausing" | "paused") {
            return record.received;
        }
        // 首屏汇总失败只降级本项。派工、继续和安装仍独立核对原凭据。
        confirmed().unwrap_or_else(|error| {
            crate::logging::business::recovery("game_install", Some(record.id), &error.to_string());
            record.received
        })
    }

    pub(super) fn restore_sample(&mut self, received: u64) {
        // 下载时来自传输管理器，交接后来自父记录。文件只补充阶段和安装计量。
        self.received = received;
        (self.snapshot_file, self.stages) = load(&self.dir, &self.record);
        let Some(last) = self.stages.last_mut().filter(|s| s.phase == self.record.phase) else {
            // 旧任务或交接时断电。合成当前显示，下一次正常采样再写文件。
            if let Err(error) = self.summarize() {
                crate::logging::business::recovery("game_install", Some(self.record.id), &error.to_string());
            }
            return;
        };
        last.received = i64::try_from(received).ok();
        // 在途缓冲可能已丢弃。旧的整包检查读数不能暗示传输已完成。
        if Some(received) != self.record.total {
            last.progress = None;
            last.stage.clear();
        }
        // 反序列化会清空上次执行的写盘速度，重启后由本轮计量重新报告。
        self.progress = last.progress.as_ref().and_then(|value| serde_json::from_value(value.clone()).ok());
    }

    pub(super) fn sample(&mut self, force: bool) {
        // 阶段边界立即刷盘；写盘故障也限频，不能让诊断失败变成下载失败。
        if matches!(self.record.phase.as_str(), "complete" | "failed" | "cancelled")
            || !force && self.last_sample.is_some_and(|t| t.elapsed().as_secs() == 0)
        {
            return;
        }
        self.last_sample = Some(Instant::now());
        if let Err(error) = self.write_sample() {
            crate::logging::business::recovery("game_install", Some(self.record.id), &error.to_string());
        }
    }

    // 同一次阶段交接可以产生多个安装子阶段；时间只用于显示，排序以写入顺序为准。
    fn summarize(&mut self) -> io::Result<()> {
        let r = &self.record;
        let frame = Frame {
            phase: &r.phase,
            stage: "",
            received: Some(self.received),
            total: r.total,
            progress: self.progress.map(serde_json::to_value).transpose()?,
            error: r.error.as_deref(),
        };
        let millis = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        frame.summarize(&mut self.stages, i64::try_from(millis).map_err(io::Error::other)?)
    }

    fn write_sample(&mut self) -> io::Result<()> {
        self.summarize()?;
        if matches!(self.snapshot_file, Destination::Blocked) {
            return Ok(());
        }
        let bytes = self.encode()?;
        self.snapshot_file.save(&self.dir, &bytes)
    }

    // 上限按实际编码长度计算。只有极长的历史才需要放弃较早阶段，当前读数始终优先。
    fn encode(&mut self) -> io::Result<Vec<u8>> {
        let r = &self.record;
        loop {
            let snapshot = Snapshot { id: r.id, directory: r.directory, plan_sha256: r.plan_sha256.clone(), stages: &self.stages };
            let bytes = serde_json::to_vec(&snapshot)?;
            if bytes.len() <= LIMIT {
                return Ok(bytes);
            }
            if self.stages.len() == 1 {
                // 诊断原文仍在父记录里。单个计量帧只包含有界的枚举和整数。
                if !self.stages[0].omit_diagnostic() {
                    return Err(invalid());
                }
                continue;
            }
            self.stages.drain(..self.stages.len() / 2);
        }
    }
}

impl Destination {
    fn save(&mut self, dir: &File, bytes: &[u8]) -> io::Result<()> {
        // 名称被占用或换绑后，本轮只留内存进度，后续采样和退役不重新认领。
        let named = leaf_mark(dir, NAME.as_ref())?;
        let written = match (&*self, named) {
            (_, None) => create(dir, bytes),
            (Self::Owned(expected), Some(mark)) if expected == &mark => replace(dir, bytes, expected),
            _ => {
                *self = Self::Blocked;
                return Err(invalid());
            }
        }?;
        *self = Self::Owned(FileMark::capture(&written)?);
        Ok(())
    }
}

// 保留实际写入的句柄，绝不重新打开同名文件为下一次更新签发印记。
fn create(dir: &File, bytes: &[u8]) -> io::Result<File> {
    let mut written = None;
    write_new_at(dir, NAME.as_ref(), |file| {
        file.write_all(bytes)?;
        written = Some(file.try_clone()?);
        Ok(())
    })?;
    written.ok_or_else(invalid)
}

fn replace(dir: &File, bytes: &[u8], expected: &FileMark) -> io::Result<File> {
    let stage = stage_metadata(dir, bytes)?;
    stage.as_file().sync_all()?;
    let fresh = FileMark::capture(stage.as_file())?;
    // 同步期间可能发生换绑。交换前查全印记，交换后再核对移出的原件。
    if leaf_mark(dir, NAME.as_ref())?.as_ref() != Some(expected) {
        return Err(invalid());
    }
    // 交换后临时名可能承载外来文件，不能交给临时文件析构器自动删除。
    let (file, path) = stage.keep().map_err(|e| e.error)?;
    let temp = path.file_name().and_then(|s| s.to_str()).ok_or_else(invalid)?;
    if let Err(error) = renameat_with(dir, temp, dir, NAME, RenameFlags::EXCHANGE) {
        if leaf_mark(dir, temp.as_ref())?.as_ref() == Some(&fresh) {
            task_cache::remove_at(dir, temp)?;
        }
        return Err(error.into());
    }
    if !moved(dir, temp, expected)? {
        undo_exchange(dir, temp, &fresh)?;
        return Err(invalid());
    }
    task_cache::remove_at(dir, temp)?;
    Ok(file)
}

fn moved(dir: &File, name: &str, expected: &FileMark) -> io::Result<bool> {
    Ok(leaf_mark(dir, name.as_ref())?.is_some_and(|m| expected.after_rename(&m)))
}

// 只在原名仍是刚写入的文件时撤销交换。再次换绑则保留双方。
fn undo_exchange(dir: &File, temp: &str, fresh: &FileMark) -> io::Result<()> {
    if moved(dir, NAME, fresh)? {
        renameat_with(dir, temp, dir, NAME, RenameFlags::EXCHANGE)?;
        if moved(dir, temp, fresh)? {
            task_cache::remove_at(dir, temp)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{frozen_slot, queue_with, queued_slot};
    use super::*;
    use crate::server::cache_management::in_test_home;

    #[test]
    fn occupied_name_before_first_sample_is_never_claimed() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (service, id) = queue_with(temp.path(), queued_slot)?;
        let (_, dir) = task_cache::open_task(temp.path(), id)?;
        // 创建任务和首次写样本之间出现了同名文件，后续跨阶段也不能覆盖它。
        task_cache::save(&dir, NAME.as_ref(), &"unrelated")?;
        assert!(service.transition(id, ("queued", "paused"))?);
        assert!(service.transition(id, ("paused", "queued"))?);
        let file = task_cache::open_record(&dir, NAME.as_ref())?.ok_or_else(invalid)?;
        assert_eq!(serde_json::from_reader::<_, String>(file)?, "unrelated");
        let state = service.lock()?;
        assert_eq!(state.slot(id)?.stages.len(), 2);
        Ok(())
    }

    #[test]
    fn replaced_last_sample_cannot_change_publication_summary_or_be_retired() -> io::Result<()> {
        // 发布阶段的恢复会读取用户安装账本，任务缓存的临时路径不能隔离该访问。
        in_test_home(
            "server::game_install::service::samples::tests::replaced_last_sample_cannot_change_publication_summary_or_be_retired",
            verify_restored_publication_summary,
        )
    }

    fn verify_restored_publication_summary() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let (service, id) = queue_with(root, |path, db| frozen_slot(path, db, "verifying"))?;
        let (_, dir) = task_cache::open_task(root, id)?;
        // 最后一帧之前仅替换 inode，保留完全合法且仍属于本计划的上一帧。
        let file = task_cache::open_record(&dir, NAME.as_ref())?.ok_or_else(invalid)?;
        let old: serde_json::Value = serde_json::from_reader(file)?;
        task_cache::save(&dir, NAME.as_ref(), &old)?;
        assert!(service.transition(id, ("verifying", "publishing"))?);
        let summary = service.publication(id)?;
        assert!(summary.mark.is_none());
        assert_eq!(summary.stages.last().ok_or_else(invalid)?.phase, "publishing");
        // 结算前掉电，重启也必须从已提交的父阶段补出发布帧。
        let restored = Service::restore((root, &service.lock()?.receipts), id, |_| unreachable!())?.ok_or_else(invalid)?;
        let (_, _, disk) = read_snapshot(&dir, &restored.record)?.ok_or_else(invalid)?;
        assert_eq!(disk.last().ok_or_else(invalid)?.phase, "verifying");
        assert_eq!(restored.stages.last().ok_or_else(invalid)?.phase, "publishing");
        Ok(())
    }
}
