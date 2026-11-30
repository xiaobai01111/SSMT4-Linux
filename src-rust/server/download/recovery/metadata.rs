//! transfer.json 是任务的提交点；路径字段保留 Linux 文件名的原始字节。

use super::{Generation, Identity, Intent, Phase, Publication, TaskId, cache, invalid};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
pub(super) struct Record {
    // 同一任务重建正文后代号会变；旧回执不能只凭任务号复用。
    pub(super) key: Generation,
    #[serde(serialize_with = "write_path", deserialize_with = "read_path")]
    pub(super) path: PathBuf,
    // 目录身份与叶名共同标识占用位置，不依赖父目录路径的拼写。
    #[serde(serialize_with = "write_location", deserialize_with = "read_location")]
    pub(super) location: (Identity, OsString),
    pub(super) job: Option<super::version_jobs::Owner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) game: Option<super::game_members::Owner>,
    // 零代尚未分配暂存文件，不能持有正文凭据。
    pub(super) stage: Option<StoredStage>,
    // 游戏文件树整体发布，换代后必须按旧 inode 回收已登记的空暂存或旧正文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) retired: Option<StoredStage>,
    pub(super) phase: Phase,
    pub(super) intent: Intent,
    pub(super) error: Option<String>,
    // EOF 只证明顺序流结束；它本身不授权把暂存文件改名。
    pub(super) eof: Option<u64>,
    pub(super) publication: Option<Publication>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct StoredStage {
    #[serde(serialize_with = "write_leaf", deserialize_with = "read_leaf")]
    pub(super) name: OsString,
    // 恢复时须分别核对目录与正文；同名替换其中之一也不可接续。
    pub(super) directory: Identity,
    pub(super) data: Identity,
}

impl Record {
    pub(super) fn load_committed(dir: &Path, task: TaskId) -> io::Result<Option<Self>> {
        let record: Option<Self> = cache::read_json(dir, "transfer.json")?;
        if let Some(r) = &record {
            r.validate(task)?;
        }
        Ok(record)
    }

    pub(super) fn validate(&self, task: TaskId) -> io::Result<()> {
        super::super::validate_target(&self.path)?;
        if self.key.task != task
            || self.key.number < 0
            || self.path.file_name() != Some(&self.location.1)
            || (self.key.number != 0) != self.stage.is_some()
        {
            return Err(invalid("任务号、目标叶名或暂存代号与记录不符"));
        }
        // 已承诺发布的阶段即使尚未完成改名，也必须留下完整发布凭据。
        if self.stage.as_ref().is_some_and(|s| !valid_stage(&s.name))
            || self.stage.is_none() && (self.publication.is_some() || self.eof.is_some())
            || matches!(self.phase, Phase::Completed | Phase::Publishing) && self.publication.is_none()
        {
            return Err(invalid("暂存或发布凭据不完整"));
        }
        Ok(())
    }

    pub(super) fn writable(&self) -> io::Result<()> {
        // 发布意图落盘后由对账决定结果，迟到的工作者不得回写进度。
        if self.phase.archived() || self.phase == Phase::Publishing {
            return Err(invalid("传输已封存，不能更改本代正文或进度"));
        }
        Ok(())
    }

    pub(super) fn notify_cache_release(&self) {
        // 子传输的归档和分块仍由父任务持有，统一在父任务结算时登记一次。
        use crate::server::cache_management::{Source, settled};
        if self.job.is_none() && self.game.is_none() {
            settled(Source::Download);
        }
    }
}

fn valid_stage(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    bytes.starts_with(b".ssmt4-download-") && !bytes.contains(&b'/') && !bytes.contains(&0)
}

fn write_path<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    write_leaf(path.as_os_str(), serializer)
}

fn read_path<'de, D: Deserializer<'de>>(input: D) -> Result<PathBuf, D::Error> {
    read_leaf(input).map(PathBuf::from)
}

// 使用字节序列而非 JSON 字符串，避免非 UTF-8 叶名在恢复时改变。
fn write_leaf<S: Serializer>(name: &OsStr, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(name.as_bytes())
}

fn read_leaf<'de, D: Deserializer<'de>>(input: D) -> Result<OsString, D::Error> {
    Vec::<u8>::deserialize(input).map(OsString::from_vec)
}

fn write_location<S: Serializer>(location: &(Identity, OsString), s: S) -> Result<S::Ok, S::Error> {
    (location.0, location.1.as_bytes()).serialize(s)
}

fn read_location<'de, D: Deserializer<'de>>(d: D) -> Result<(Identity, OsString), D::Error> {
    let (id, leaf) = <(Identity, Vec<u8>)>::deserialize(d)?;
    Ok((id, OsString::from_vec(leaf)))
}
