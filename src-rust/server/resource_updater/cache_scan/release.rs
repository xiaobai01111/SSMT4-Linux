//! 探查与解绑共用原资源业务锁，并依靠窗口内重新取得的初始化凭据。

use super::{Area, BUSY, Scan, bootstrap::ready_receipt, cache};
use crate::server::{
    cache_management::{Inventory, Release, Usage},
    filesystem::FileMark,
    resource_updater::{
        bootstrap_receipt::{self, Candidate},
        disk::Disk,
        invalid,
        manifest::FULL_LIMIT,
    },
};
use std::{fs::File, io, path::Path};

pub(crate) fn cache_release(root: &Path, request: &Release<'_>) -> io::Result<bool> {
    let Some(area) = Area::locate(root)? else {
        // 资源缓存可由原业务移除；整个活动数据根断开时仍应上报错误。
        request.inventory(root)?;
        return Ok(false);
    };
    let disk = idle(&area)?;
    // 固定目录和活动配置库保持同一个数据布局，盘点后换盘不会保留授权。
    let mut found = request.inventory(root)?;
    // 回收范围只有两份初始化候选。回执、活跃清单、游戏及恢复记录保留给原业务。
    let (_, name) = selected(&area, &request.expected.path)?;
    let Some(file) = cache::open_record(&area.records, name, FULL_LIMIT as u64)? else {
        return Ok(false);
    };
    // 相同的判定会拒绝引用仍存在、活动副本损坏及同字节新 inode。
    Scan { area: &area, disk: Some(&disk), usage: Usage::RecoveryRequired, out: &mut found }.bootstrap()?;
    area.named(Some(&disk))?;
    request.unlink(request.find(&found)?, &area.records, &file)
}

fn selected(area: &Area, path: &Path) -> io::Result<(usize, &'static str)> {
    bootstrap_receipt::NAMES.into_iter().enumerate().find(|(_, name)| area.path.join(name) == path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            crate::UiIssue::new("cache.reason.resourceCandidateUnregistered", "资源清理请求不属于已登记的初始化候选"),
        )
    })
}

fn idle(area: &Area) -> io::Result<Disk> {
    // 同原资源恢复一样按先活动根后恢复区的顺序取得业务锁。
    area.lease()?.ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, crate::UiIssue::new("cache.reason.resourceBusy", BUSY)))
}

pub(crate) fn cache_restore_candidate(
    (root, path): (&Path, &Path),
    (key, original, returned): (&str, &FileMark, &FileMark),
    found: &mut Inventory,
) -> io::Result<()> {
    let area = Area::locate(root)?.ok_or_else(|| invalid("资源恢复区缺失"))?;
    let disk = idle(&area)?;
    let (index, name) = selected(&area, path)?;
    let Some(candidate) = returned_candidate(&area.records, name, (original, returned))? else {
        return Ok(());
    };
    let (proof, _) = ready_receipt(&area.records, &disk, found)?;
    let proof = proof.filter(|proof| proof.key(index, name) == key).ok_or_else(|| invalid("已还原资源候选，原业务回执或代次仍待核对"))?;
    // 资源锁、发布账本及重新固定的候选均已核对，只更新原回执的一项 ctime。
    area.named(Some(&disk))?;
    proof.rebind_restored(&area.records, index, (original, &candidate))
}

fn returned_candidate(dir: &File, name: &str, (original, returned): (&FileMark, &FileMark)) -> io::Result<Option<Candidate>> {
    // 归还后原业务可以正当消费这份候选，此时无需给其他文件移交凭据。
    let Some(candidate) = Candidate::inspect(dir, name)? else {
        return Ok(None);
    };
    if !original.after_rename(returned) || FileMark::capture(&candidate.file)? != *returned {
        return Err(invalid("还原候选在业务核对前已经变化"));
    }
    Ok(Some(candidate))
}
