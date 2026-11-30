//! 每个资源缓存目录独占一个发布槽。日志和活动文件的状态转换都在同一根锁内进行。

use super::{Intent, Phase, conflict, intent::digest};
use crate::server::{
    filesystem::write_at,
    resource_updater::{
        cache,
        disk::Disk,
        manifest::{self, FULL_LIMIT},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufWriter, Read, Write},
};

use cache::PUBLICATION as NAME;
// 三份有界的 TOML 原文，JSON 最坏会把一个字节转义为六个字符；其余字段均有固定上界。
const LIMIT: u64 = (3 * 6 * FULL_LIMIT + 2048) as u64;

// 保存时只借用意图，加载时再拥有它，避免每次推进都复制三份清单原文。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<T> {
    phase: Phase,
    checksum: [u8; 32],
    intent: T,
}

/// 探测发布槽是否被占用，不在这里解释内容；损坏的日志同样阻止新写入。
pub(in crate::server::resource_updater) fn exists(disk: &Disk) -> io::Result<bool> {
    Ok(cache::open_record(&disk.cache()?, NAME, u64::MAX)?.is_some())
}

pub(in crate::server::resource_updater) fn discard(disk: &Disk) -> io::Result<()> {
    // 已核验完整替换树后，即使旧日志内容损坏也可结清；不能把链接当作日志。
    cache::remove_record(&disk.cache()?, NAME)
}

pub(in crate::server::resource_updater) struct Pending {
    pub(in crate::server::resource_updater) intent: Intent,
    phase: Phase,
    // 阶段推进时意图不变；缓存其摘要以免反复散列完整清单。
    identity: [u8; 32],
}

impl Pending {
    pub(super) fn begin(disk: &Disk, intent: Intent) -> io::Result<Self> {
        let dir = disk.cache()?;
        let pending = Self { phase: Phase::Prepared, identity: intent.identity(), intent };
        // 首次写入没有可比较的旧身份，改名前只能接受空槽。
        pending.save(&dir, Phase::Prepared, || {
            if cache::open_record(&dir, NAME, u64::MAX)?.is_some() {
                return Err(conflict(NAME, "已有未结清的发布"));
            }
            Ok(())
        })?;
        Ok(pending)
    }

    pub(in crate::server::resource_updater) fn load(disk: &Disk) -> io::Result<Option<Self>> {
        let dir = disk.cache()?;
        let pending = Self::load_from(&dir)?;
        if pending.is_some() {
            // 重启可能恰好看见已改名、父目录尚未同步的记录。后续推进须基于持久阶段。
            dir.sync_all()?;
        }
        Ok(pending)
    }

    fn load_from(dir: &File) -> io::Result<Option<Self>> {
        let Some(file) = cache::open_record(dir, NAME, LIMIT)? else {
            return Ok(None);
        };
        // 文件打开时已检查长度，但外部进程仍可能追加；多读一字节即可发现越界。
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(conflict(NAME, "发布日志超出大小限制"));
        }
        let record: Record<Intent> =
            serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{NAME} 损坏：{e}")))?;
        Self::from_record(record).map(Some)
    }

    fn from_record(Record { phase, checksum, intent }: Record<Intent>) -> io::Result<Self> {
        // 整体上限只保护 JSON 解码；每份解码后的清单仍须满足自身的限制。
        if [intent.new_manifest.len(), intent.old_ledger.len(), intent.new_ledger.len()].into_iter().any(|len| len == 0 || len > FULL_LIMIT)
        {
            return Err(conflict(NAME, "发布日志中的资源大小无效"));
        }
        // 总索引是固定例外，其余路径都必须是单层资源目录中的正式清单名。
        if intent.path.len() > 80 || (intent.path != manifest::INDEX && manifest::child_id(&intent.path).is_err()) {
            return Err(conflict(NAME, "发布日志中的资源路径无效"));
        }
        let pending = Self { identity: intent.identity(), phase, intent };
        // 先验证边界再检查摘要；摘要匹配不能证明账本语义或活动文件状态正确。
        if checksum != pending.checksum(phase) {
            return Err(conflict(NAME, "发布日志的完整性校验失败"));
        }
        Ok(pending)
    }

    pub(in crate::server::resource_updater) fn phase(&self) -> Phase {
        self.phase
    }

    // 同一意图的不同持久阶段必须有不同的校验值，否则篡改阶段无法被发现。
    fn checksum(&self, phase: Phase) -> [u8; 32] {
        let mut bytes = [0; 33];
        bytes[0] = phase as u8;
        bytes[1..].copy_from_slice(&self.identity);
        digest(&bytes)
    }

    fn save(&self, dir: &File, phase: Phase, check: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let record = Record { phase, checksum: self.checksum(phase), intent: &self.intent };
        write_at(dir, OsStr::new(NAME), |file| {
            let mut writer = BufWriter::new(file);
            serde_json::to_writer(&mut writer, &record)?;
            // 必须先把用户态缓冲写入暂存文件，再核对旧记录并让 write_at 提交改名。
            writer.flush()?;
            #[cfg(test)]
            super::probe::hit(super::probe::RECORD_STAGED)?;
            // 完成暂存后再次核对原记录，不能覆盖外部留下的另一项发布。
            check()
        })
    }

    fn check_current(&self, dir: &File) -> io::Result<()> {
        if Self::load_from(dir)?.is_some_and(|p| p.phase == self.phase && p.identity == self.identity) {
            Ok(())
        } else {
            Err(conflict(NAME, "发布记录已改变"))
        }
    }

    pub(in crate::server::resource_updater) fn advance(&mut self, disk: &Disk, phase: Phase) -> io::Result<()> {
        if !matches!((self.phase, phase), (Phase::Prepared, Phase::Manifest) | (Phase::Manifest, Phase::Ledger)) {
            return Err(conflict(NAME, "发布日志不能跳过阶段或回退"));
        }
        let dir = disk.cache()?;
        self.save(&dir, phase, || self.check_current(&dir))?;
        // 只有日志成功持久化后，内存阶段才可改变；失败时仍代表原来的记录。
        self.phase = phase;
        Ok(())
    }

    pub(in crate::server::resource_updater) fn clear(&self, disk: &Disk) -> io::Result<()> {
        let dir = disk.cache()?;
        // 不能把后来占用同一槽的另一项发布当作自己的记录删除。
        self.check_current(&dir)?;
        cache::remove_record(&dir, NAME)?;
        // 正常发布与重启对账在此共享终态。尚未改名的意图撤销没有发布新账本。
        if self.phase == Phase::Ledger {
            crate::server::cache_management::settled(crate::server::cache_management::Source::ResourceUpdater);
        }
        Ok(())
    }
}
