//! 初始化候选需要 ready 和同代回执。忙锁、恢复点和缺失的数据库都阻止授权。

use super::{BUSY_REASON, ROOT_UNKNOWN_REASON, Scan, cache, claim, recovery};
use crate::server::{
    cache_management::{Inventory, Reason, Usage},
    resource_updater::{
        bootstrap::{self, Phase},
        bootstrap_receipt::{self, Candidate, Receipt},
        disk::Disk,
    },
};
use std::{fs::File, io};

const UNKNOWN: Reason = Reason::known("cache.reason.bootstrapReceiptMissing", "未发现可核对的原始初始化回执");
const RECOVERY: Reason = Reason::known("cache.reason.bootstrapRecoveryPending", "资源初始化或恢复尚未结清");

type Proof = (Option<Receipt>, Usage);

impl Scan<'_> {
    pub(super) fn bootstrap(&mut self) -> io::Result<()> {
        // 旧安装或空缓存没有初始化现场时，无需再查询业务数据库。
        if !present(&self.area.records)? {
            return Ok(());
        }
        let (proof, (usage, reason)) = self.approval();
        // 先保留支撑凭据，再检查两个候选。当一份候选已回收时仍可检查另一份。
        self.receipt(proof.as_ref(), (usage, reason.clone()))?;
        for member in bootstrap_receipt::NAMES.into_iter().enumerate() {
            self.candidate(member, proof.as_ref(), (usage, reason.clone()))?;
        }
        Ok(())
    }

    fn receipt(&mut self, proof: Option<&Receipt>, (usage, reason): (Usage, Reason)) -> io::Result<()> {
        let name = bootstrap_receipt::NAME;
        let Some(verified) = proof else {
            return self.record(name, usage, reason);
        };
        // 单个候选可能已被业务删除，剩余同代候选仍需要这份回执。
        let owner = claim(name, Usage::InUse, Reason::known("cache.reason.bootstrapReceiptInUse", "同代初始化候选仍使用此原始身份回执"));
        self.out.observe(owner, self.area.path.join(name), &verified.file)
    }

    fn approval(&mut self) -> (Option<Receipt>, (Usage, Reason)) {
        // 忙锁或活动盘不可用时继续计量，只使用当前已知业务保护状态。
        let Some(disk) = self.disk else {
            let reason = if self.usage == Usage::InUse { BUSY_REASON } else { ROOT_UNKNOWN_REASON };
            return (None, (self.usage, reason));
        };
        match ready_receipt(&self.area.records, disk, self.out) {
            Ok((proof, Usage::Unknown)) => (proof, (Usage::Unknown, UNKNOWN)),
            Ok((_, usage)) => (None, (usage, RECOVERY)),
            Err(error) => {
                self.out.issues.push(format!("资源初始化结算：{error}"));
                (None, (Usage::RecoveryRequired, Reason::known("cache.reason.bootstrapSettlementUnproven", "未能核实活动资源已结算")))
            }
        }
    }

    fn candidate(&mut self, (index, name): (usize, &str), proof: Option<&Receipt>, (usage, reason): (Usage, Reason)) -> io::Result<()> {
        // 一个候选已经没了时，下一份仍用同一回执独立复核。
        let Some(proof) = proof else {
            return self.record(name, usage, reason);
        };
        match Candidate::inspect(&self.area.records, name) {
            Ok(Some(candidate)) => self.verified_candidate((index, name), proof, &candidate),
            Ok(None) => Ok(()),
            Err(error) => {
                // 不能核对时仍计量名字当前指向的对象，避免把读取异常算作空间为零。
                self.out.issues.push(format!("资源初始化 {name}：{error}"));
                self.record(
                    name,
                    Usage::Unknown,
                    Reason::known("cache.reason.bootstrapIdentityUnproven", "无法核对资源初始化候选的原始身份"),
                )
            }
        }
    }

    fn verified_candidate(&mut self, (index, name): (usize, &str), proof: &Receipt, candidate: &Candidate) -> io::Result<()> {
        if !proof.matches(index, candidate) {
            // 即使新文件内容相同，只有原 inode 可以取得释放状态。
            return self.record(
                name,
                Usage::Unknown,
                Reason::known("cache.reason.bootstrapReceiptMismatch", "同名候选的原始身份或摘要与回执不符"),
            );
        }
        // 回执代次和同一描述符形成清理复核的共同输入。
        let mut owner = claim(
            name,
            Usage::Released(proof.released_at()),
            Reason::known("cache.reason.bootstrapSettled", "资源初始化已结算且候选身份与发布回执相符"),
        );
        owner.key = proof.key(index, name);
        self.out.observe(owner, self.area.path.join(name), &candidate.file)
    }
}

fn present(records: &File) -> io::Result<bool> {
    // 类型异常仍算占名，依据原状态报告，不能把它解释成空缓存。
    for name in bootstrap_receipt::NAMES.into_iter().chain([bootstrap_receipt::NAME]) {
        if cache::occupied(records, name)? {
            return Ok(true);
        }
    }
    Ok(false)
}

// 当前业务仍占用时给明确原因；已结但回执损坏时只保留未知状态。
pub(super) fn ready_receipt(records: &File, disk: &Disk, out: &mut Inventory) -> io::Result<Proof> {
    if recovery::recovering(records)? {
        return Ok((None, Usage::RecoveryRequired));
    }
    let db = out.database().ok_or_else(|| out.database_error())?;
    if !matches!(bootstrap::phase(db)?, Phase::Ready(_)) {
        return Ok((None, Usage::RecoveryRequired));
    }
    // 读到 ready 只证明业务状态已结，还必须找到能绑定实际磁盘的凭据。
    let result = Receipt::load(records).and_then(|receipt| published(disk, receipt));
    match result {
        Ok(proof) => Ok((proof, Usage::Unknown)),
        Err(error) => {
            out.issues.push(format!("资源初始化凭据：{error}"));
            Ok((None, Usage::Unknown))
        }
    }
}

fn published(disk: &Disk, receipt: Option<Receipt>) -> io::Result<Option<Receipt>> {
    // 当前活动副本核验后，逐文件还需绑定原 inode，等字节替换物不能直接授权。
    match receipt {
        Some(held) if held.published(disk)? => Ok(Some(held)),
        _ => Ok(None),
    }
}
