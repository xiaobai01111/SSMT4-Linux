//! 初始化回执证明两个固定候选的原始身份。SQLite 单独证明真实发布是否已结。

use super::{cache, disk::Disk, invalid};
use crate::server::{
    filesystem::{FileMark, write_at},
    task_cache,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::File,
    io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod candidate;
pub(super) use candidate::{Candidate, Pending};
use candidate::{ContentStamp, Identity, Seal, body, stamp};

pub(super) const NAMES: [&str; 2] = ["bootstrap-index.toml", "bootstrap-package.toml"];
pub(super) const NAME: &str = ".bootstrap-receipt.json";
// 回执只含固定数量的摘要及身份，限制异常文件读取。
const LIMIT: u64 = 4096;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    // 迁移复制会改变身份。旧文件仍可由初始化流程按内容重放。
    root: Identity,
    files: [Seal; 2],
    // 以 UNIX_EPOCH 为基准，允许在系统时钟异常时留下手动回收资格。
    settled: Option<Duration>,
}

pub(super) struct Receipt {
    pub file: File,
    record: Record,
    stamp: ContentStamp,
}

impl Receipt {
    // 调用方持有资源根和缓存锁，并已同步两个候选，还没有提交 initializing。
    pub(super) fn record_originals(disk: &Disk, pending: &Pending) -> io::Result<()> {
        let root = Identity::from(&disk.root().metadata()?);
        Self::save(&disk.cache()?, &Record { root, files: seals(pending), settled: None }, None)
    }

    fn save(dir: &File, record: &Record, prior: Option<ContentStamp>) -> io::Result<()> {
        write_at(dir, OsStr::new(NAME), |file| {
            serde_json::to_writer(file, record)?;
            Self::still_named(dir, prior)
        })
    }

    fn still_named(dir: &File, prior: Option<ContentStamp>) -> io::Result<()> {
        // 临时回执写完后再核对仍占用发布名的旧记录，防止覆盖不同代的回执。
        let Some(expected) = prior else { return Ok(()) };
        let current = cache::pin(dir, Path::new(NAME))?;
        if stamp(&current.metadata()?) != expected {
            return Err(invalid("资源初始化回执已变化"));
        }
        Ok(())
    }

    pub(super) fn load(dir: &File) -> io::Result<Option<Self>> {
        // 打开和解码共用同一描述符，判定与展示不会归给随后换入的同名文件。
        let Some(file) = cache::open_record(dir, NAME, LIMIT)? else {
            return Ok(None);
        };
        let (bytes, stamp) = body(&file, LIMIT)?;
        let record = serde_json::from_slice(&bytes).map_err(invalid)?;
        Ok(Some(Self { file, record, stamp }))
    }

    fn same_root(&self, disk: &Disk) -> io::Result<bool> {
        Ok(self.record.root == Identity::from(&disk.root().metadata()?))
    }

    pub(super) fn matches(&self, index: usize, candidate: &Candidate) -> bool {
        self.record.files[index] == candidate.seal
    }

    pub(super) fn rebind_restored(mut self, dir: &File, index: usize, (original, returned): (&FileMark, &Candidate)) -> io::Result<()> {
        // 已更新后退出是幂等情况，同一份新印记不必重复发布回执。
        if self.matches(index, returned) {
            return Ok(());
        }
        if !self.record.files[index].approves_restore(original, &returned.seal) {
            return Err(invalid("还原候选与业务原始印记或摘要不符"));
        }
        // 原文件发布时刻不变。只承接该次已记录的归还，不延长或跳过原保留期。
        self.record.files[index] = returned.seal;
        Self::save(dir, &self.record, Some(self.stamp))
    }

    pub(super) fn key(&self, index: usize, name: &str) -> String {
        // 两个候选可单独回收，按各自的释放身份生成盘点键。
        let Identity(device, inode) = self.record.files[index].file;
        format!("resource/bootstrap/{name}/{device}/{inode}")
    }

    /// 旧版已提交状态仍能工作。只有匹配当前活动根和两个发布副本的回执可作为释放凭据。
    pub(super) fn published(&self, disk: &Disk) -> io::Result<bool> {
        if !self.same_root(disk)? {
            return Ok(false);
        }
        let directory = task_cache::local_child(disk.root(), OsStr::new("resource"))?;
        for (name, expected) in ["sources.toml", "package.toml"].into_iter().zip(self.record.files) {
            let Some(actual) = Candidate::inspect(&directory, name)? else {
                return Ok(false);
            };
            if actual.seal.hash != expected.hash {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn released_at(&self) -> Option<SystemTime> {
        // 两个持久化步骤之间退出时，没有时刻的回执只提供手动回收资格。
        self.record.settled.and_then(|age| UNIX_EPOCH.checked_add(age))
    }

    pub(super) fn mark_ready(mut self, disk: &Disk, pending: &Pending) -> io::Result<()> {
        if !self.same_root(disk)? || self.record.files != seals(pending) {
            return Ok(());
        }
        let cache = disk.cache()?;
        // 只有 ready 成功提交的调用者能写释放时刻。重开不补记推测的时间。
        self.record.settled = SystemTime::now().duration_since(UNIX_EPOCH).ok();
        Self::save(&cache, &self.record, Some(self.stamp))
    }

    pub(super) fn clear_ready(disk: &Disk) -> io::Result<()> {
        let cache = disk.cache()?;
        // 初始化之外的业务打开不能因未知缓存回执阻断；盘点入口会单独报告问题。
        if let Ok(Some(receipt)) = Self::load(&cache)
            && matches!(receipt.published(disk), Ok(true))
        {
            receipt.clear(&cache)?;
        }
        Ok(())
    }

    fn clear(&self, cache: &File) -> io::Result<()> {
        // 如果只解绑了一半，幸存候选继续依赖同一回执。替代文件也不能连带删除。
        let mut empty = true;
        for (index, name) in NAMES.into_iter().enumerate() {
            match Candidate::inspect(cache, name) {
                Ok(Some(current)) => empty &= self.matches(index, &current) && current.unlink(cache, name)?,
                Ok(None) => (),
                Err(error) if error.kind() == io::ErrorKind::InvalidData => empty = false,
                Err(error) => return Err(error),
            }
        }
        if empty && stamp(&self.file.metadata()?) == self.stamp {
            // 先同步正文解绑，回执最后删除。断电后缺一份候选仍可继续结算。
            cache::remove_opened(cache, NAME, &self.file)?;
        }
        Ok(())
    }
}

fn seals(pending: &Pending) -> [Seal; 2] {
    pending.each_ref().map(|item| item.seal)
}
