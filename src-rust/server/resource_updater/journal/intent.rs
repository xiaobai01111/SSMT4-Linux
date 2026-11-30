//! 保存准备时的精确磁盘状态与新内容，账本只允许改变本次发布对应的一项。

use super::super::{
    Store,
    disk::Disk,
    ledger::Ledger,
    manifest::{self, INDEX, Index, PACKAGE},
};
use super::{Phase, conflict};
use crate::server::resource_version::ResourceVersion;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::resource_updater) struct Intent {
    pub(in crate::server::resource_updater) path: String,
    // 未登记资源保留 None；已有资源只保存旧文件身份，新资源内容则必须持久保存。
    pub(super) old_version: Option<ResourceVersion>,
    pub(super) old_manifest: Option<[u8; 32]>,
    pub(super) new_version: ResourceVersion,
    pub(in crate::server::resource_updater) new_manifest: String,
    // 活动账本允许用户原有的排版，恢复按字节识别事务前后的两个状态。
    pub(super) old_ledger: String,
    pub(in crate::server::resource_updater) new_ledger: String,
}

impl Intent {
    /// 只接受在持锁后重新核对过的活动版本，调用者给出的版本来自来源预检。
    pub(super) fn draft(store: &Store, path: &str, (bytes, version): (&[u8], ResourceVersion)) -> io::Result<Option<(Self, Ledger)>> {
        let (old_ledger, before) = active_ledger(store)?;
        let old_version = before.version(path)?;
        let old_file = store.disk.read_bytes(path)?;
        check_old_file(path, old_file.as_deref(), old_version)?;
        if old_version.is_some_and(|old| version <= old) {
            return Ok(None);
        }
        if let Some(index) = check_new_file(path, bytes, version)? {
            // 在发布最终索引前确认每个候选子项已登记且对应的活动文件完整。
            before.covers(index, &store.disk)?;
            before.verify_except(&store.disk, INDEX)?;
        }
        // 编码发生在持久化意图前，任何错误都不会改变当前文件。
        let mut ledger = before;
        ledger.set_version(path, version)?;
        let new_ledger = ledger.to_bytes()?;
        let intent = Self {
            path: path.to_owned(),
            old_version,
            old_manifest: old_file.as_deref().map(digest),
            new_version: version,
            new_manifest: std::str::from_utf8(bytes).map_err(super::super::invalid)?.to_owned(),
            old_ledger: String::from_utf8(old_ledger).map_err(super::super::invalid)?,
            new_ledger: String::from_utf8(new_ledger).map_err(super::super::invalid)?,
        };
        Ok(Some((intent, ledger)))
    }

    /// 摘要将路径、版本、旧文件身份和两份账本绑定到新内容，各字段包含长度边界。
    /// 同一份意图在阶段推进时保持身份不变，恢复可检测事务被替换。
    pub(super) fn identity(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash_field(&mut hash, b"ssmt4.resource_publication.v1");
        hash_field(&mut hash, self.path.as_bytes());
        hash_version(&mut hash, self.old_version);
        hash_field(&mut hash, self.old_manifest.as_slice().as_flattened());
        hash_version(&mut hash, Some(self.new_version));
        for field in [self.new_manifest.as_bytes(), self.old_ledger.as_bytes(), self.new_ledger.as_bytes()] {
            hash_field(&mut hash, field);
        }
        hash.finalize().into()
    }

    /// 摘要只能发现记录被改动；还须校验账本的语义与本次发布一致。
    pub(in crate::server::resource_updater) fn verify(&self, disk: &Disk) -> io::Result<()> {
        let mut expected = Ledger::from_bytes(self.old_ledger.as_bytes())?;
        self.check_previous(&expected)?;
        let after = Ledger::from_bytes(self.new_ledger.as_bytes())?;
        expected.set_version(&self.path, self.new_version)?;
        if after != expected {
            return Err(conflict(&self.path, "日志中的账本改变了发布范围之外的条目"));
        }
        let index = check_new_file(&self.path, self.new_manifest.as_bytes(), self.new_version)?;
        if let Some(index) = index {
            after.covers(index, disk)?;
        }
        // 子项仍须与保存的账本匹配，尤其不能为有缺损子项的最终索引补写账本。
        after.verify_except(disk, &self.path)
    }

    fn check_previous(&self, before: &Ledger) -> io::Result<()> {
        let registered = before.version(&self.path)?;
        // 即使记录的摘要正确，也不允许一项发布降级或缺少旧文件身份。
        if registered != self.old_version
            || registered.is_some() != self.old_manifest.is_some()
            || registered.is_some_and(|old| self.new_version <= old)
        {
            return Err(conflict(&self.path, "日志中的旧版本或文件身份不合法"));
        }
        Ok(())
    }

    /// 只有两份实际文件均符合记录才能恢复，高版本或同版本异文也会触发冲突。
    pub(in crate::server::resource_updater) fn observe(&self, disk: &Disk) -> io::Result<Phase> {
        let manifest = disk.read_bytes(&self.path)?;
        let ledger = disk.read_bytes(PACKAGE)?;
        let manifest = manifest.as_deref();
        if manifest == Some(self.new_manifest.as_bytes()) {
            return self.observe_ledger(ledger.as_deref());
        }
        if ledger.as_deref() == Some(self.old_ledger.as_bytes()) && manifest.map(digest) == self.old_manifest {
            check_old_file(&self.path, manifest, self.old_version)?;
            return Ok(Phase::Prepared);
        }
        Err(conflict(&self.path, "活动文件与日志记录的旧内容或新内容冲突"))
    }

    // 文件已经发布时，只能用原始字节确认待补的旧账本或已发布的新账本。
    fn observe_ledger(&self, observed: Option<&[u8]>) -> io::Result<Phase> {
        match observed {
            Some(bytes) if bytes == self.old_ledger.as_bytes() => Ok(Phase::Manifest),
            Some(bytes) if bytes == self.new_ledger.as_bytes() => Ok(Phase::Ledger),
            _ => Err(conflict(&self.path, "活动账本内容与日志冲突")),
        }
    }
}

fn hash_field(hash: &mut Sha256, field: &[u8]) {
    hash.update((field.len() as u64).to_le_bytes());
    hash.update(field);
}

fn hash_version(hash: &mut Sha256, version: Option<ResourceVersion>) {
    // 保留旧日志的八字节版本编码及缺失标记；点分版本是独立长度的字段。
    match version {
        None => hash_field(hash, &(-1_i64).to_le_bytes()),
        Some(ResourceVersion::Legacy(n)) => hash_field(hash, &n.to_le_bytes()),
        Some(ResourceVersion::SemVer(parts)) => {
            hash_field(hash, parts.map(u64::to_le_bytes).as_flattened());
        }
    }
}

// 从锁住的文件回读账本版本，不只依赖发布前保留的内存状态。
fn active_ledger(store: &Store) -> io::Result<(Vec<u8>, Ledger)> {
    let bytes = store.disk.read_bytes(PACKAGE)?;
    let bytes = bytes.ok_or_else(|| conflict(PACKAGE, "发布前缺少活动账本"))?;
    let ledger = Ledger::from_bytes(&bytes)?;
    // 用户直接编辑账本时，不能沿用同一次 Store 打开时的登记内容。
    if ledger != store.ledger {
        return Err(conflict(PACKAGE, "活动账本已在当前会话中改变"));
    }
    Ok((bytes, ledger))
}

// 只核对活动清单与其账本中的条目；其他清单的检查由打开 Store 和发布索引完成。
fn check_old_file(path: &str, bytes: Option<&[u8]>, version: Option<ResourceVersion>) -> io::Result<()> {
    let observed = bytes.map(|bytes| manifest::validate_local(path, bytes)).transpose()?;
    // 已登记文件须存在且版本精确相等，未登记的同名文件也不能被覆盖。
    if observed != version {
        return Err(conflict(path, "活动清单版本与账本记录不一致"));
    }
    Ok(())
}

fn check_new_file(path: &str, bytes: &[u8], expected: ResourceVersion) -> io::Result<Option<Index>> {
    // 保留已核验的索引，供调用方检查候选子项，无需再次解码。
    if path == INDEX {
        let index = Index::from_bytes(bytes)?;
        require_version(path, index.version, expected)?;
        return Ok(Some(index));
    }
    let observed = manifest::validate_remote(path, bytes)?;
    require_version(path, observed, expected)?;
    Ok(None)
}

fn require_version(path: &str, observed: ResourceVersion, expected: ResourceVersion) -> io::Result<()> {
    if observed != expected {
        return Err(conflict(path, "完整清单的版本与预检结果不一致"));
    }
    Ok(())
}

pub(super) fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
