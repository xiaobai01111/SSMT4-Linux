//! 发布意图先于 rename；只有目录及正文都持久且对账后才能记录 Completed。

use super::super::Integrity;
use super::super::integrity::hash_span;
use super::super::storage::{Stage, Target, identity};
use super::metadata::StoredStage;
use super::{Generation, Intent, Phase, Record, TransferJournal, lookup, request};
use std::{fs::File, io};

/// 本地摘要即使未对照外部清单，也可证明重命名后的文件来自同一代。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(in super::super) struct Publication {
    pub(in super::super) length: u64,
    pub(in super::super) digest: [u8; 32],
    pub(in super::super) integrity: Integrity,
}

impl Publication {
    /// 读取固定文件描述符，最终路径可能已在上次 rename 后可见。
    pub(super) fn verify(&self, file: &File) -> io::Result<()> {
        if self.length != file.metadata()?.len() {
            return Err(mismatch("发布对象与记录的长度不同"));
        }
        // 仅长度一致并不能识别同长度的数据替换。
        let digest = hash_span(file, 0..self.length, &|| false)?;
        if self.digest != digest {
            return Err(mismatch("发布对象与记录的本地摘要不同"));
        }
        Ok(())
    }
}

/// 同步后的同一暂存身份和验证结果。不能用未同步的网络回执构造。
pub(in super::super) struct PreparedPublication {
    file_id: super::Identity,
    publication: Publication,
}

impl Publication {
    pub(in super::super) fn sync(self, stage: &Stage) -> io::Result<PreparedPublication> {
        let file = stage.file();
        file.sync_all()?;
        length_checked(file, self.length)?;
        let file_id = identity(file)?;
        Ok(PreparedPublication { file_id, publication: self })
    }
}

impl Record {
    fn begin_publish(&mut self, prepared: PreparedPublication) -> io::Result<()> {
        if self.phase != Phase::Verifying || self.intent != Intent::Run || self.stage.as_ref().map(|s| s.data) != Some(prepared.file_id) {
            return Err(mismatch("验证结果与传输意图或固定文件不符"));
        }
        self.phase = Phase::Publishing;
        self.publication = Some(prepared.publication);
        Ok(())
    }

    fn complete_publish(&mut self) -> io::Result<()> {
        if !matches!(self.phase, Phase::Publishing | Phase::Completed) || self.publication.is_none() {
            return Err(mismatch("缺少可提交的发布意图"));
        }
        self.phase = Phase::Completed;
        self.error = None;
        Ok(())
    }
}

impl TransferJournal {
    /// 本进程刚完成的归档可用发布凭据核对已打开的安装句柄，不能仅比较文件名。
    pub(in super::super) fn verified_file(&self, task: super::TaskId, file: &File, digest: &[u8; 32]) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Ok(false);
        }
        let Some(record) = lookup(&self.journal.root, task)? else {
            return Ok(false);
        };
        let proof = Publication { length: meta.len(), digest: *digest, integrity: Integrity::Verified };
        if record.phase != Phase::Completed
            || record.publication != Some(proof)
            || record.stage.as_ref().map(|s| s.data) != Some((meta.dev(), meta.ino()))
        {
            return Ok(false);
        }
        let spec = request::load(&self.dir(task)?, task, record.path)?;
        Ok(spec.sha256 == Some(*digest))
    }

    /// 顺序正文的 EOF 由网络层先验定。未同步的数据不能进入持久完成判断。
    pub(in super::super) fn record_eof(&self, key: Generation, file: &File, length: u64) -> io::Result<()> {
        // 控制排空时也可保存完整 EOF，下一阶段仍由 Pause 或 Cancel 意图阻止。
        // 同步可能失败，记录必须在系统调用成功之后提交。
        file.sync_data()?;
        length_checked(file, length)?;
        let file_id = identity(file)?;
        self.update(key, |record| {
            record.writable()?;
            if record.phase == Phase::Paused || record.stage.as_ref().map(|s| s.data) != Some(file_id) {
                return Err(mismatch("顺序流结束回执不属于活动暂存文件"));
            }
            record.eof = Some(length);
            Ok(())
        })
    }

    /// 从 Verifying 进入 Publishing 也是控制请求不能再中断发布的边界。
    pub(in super::super) fn prepare_publication(&self, key: Generation, stage: &Stage, verified: Publication) -> io::Result<()> {
        // 同步暂存的元数据也影响随后 rename 后可否按原身份重开。
        self.begin_publication(key, verified.sync(stage)?)
    }

    /// 阶段锁中只切换短小的提交记录，文件已在上一步同步。
    pub(in super::super) fn begin_publication(&self, key: Generation, prepared: PreparedPublication) -> io::Result<()> {
        self.update(key, |record| record.begin_publish(prepared))
    }

    /// 调用者须已完成无覆盖 rename 和两处目录的同步。
    pub(in super::super) fn complete_publication(&self, key: Generation) -> io::Result<()> {
        self.update(key, Record::complete_publish)
    }
}

// 文件长度不匹配时不得根据 EOF 或网络上报的长度提前发布。
fn length_checked(file: &File, expected: u64) -> io::Result<()> {
    if expected != file.metadata()?.len() {
        return Err(mismatch("已结束的正文长度与暂存文件不同"));
    }
    Ok(())
}

/// 本地恢复凭证同时绑定 inode 和 SHA-256，文件名相同不能代替任一证据。
fn verify_final(target: &Target, expected: super::Identity, saved: Publication) -> io::Result<()> {
    let actual = target.final_file()?;
    if expected != identity(&actual)? {
        return Err(mismatch("最终名称处的文件身份不同"));
    }
    saved.verify(&actual)
}

fn mismatch(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

// 原名和最终名不能同时指向一份有效的发布数据。
pub(super) fn inspect_publication(target: &Target, saved: &StoredStage, proof: Publication) -> io::Result<Option<Stage>> {
    let stage = Stage::reopen(target, &saved.name, (saved.directory, saved.data));
    let present = target.vacant();
    match (stage, present) {
        (Ok(stage), Ok(())) => {
            proof.verify(stage.file())?;
            Ok(Some(stage))
        }
        (Err(stage), Err(destination)) if after_rename(&stage, &destination) => {
            verify_final(target, saved.data, proof)?;
            Ok(None)
        }
        _ => Err(mismatch("暂存和最终名称的现场不符合发布意图")),
    }
}

// 目标必须存在且暂存数据的唯一原名必须消失；任一权限错误都需人工核对。
fn after_rename(stage: &io::Error, target: &io::Error) -> bool {
    stage.kind() == io::ErrorKind::NotFound && target.kind() == io::ErrorKind::AlreadyExists
}
