//! 同一卷累计尚未暂存的写入；预检不是预留，实际写入仍需处理空间和配额错误。
use rustix::fs::fstatvfs;
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Default)]
pub(in crate::server::metadata) struct StageBudget {
    // 同一文件系统上的绑定挂载共享空闲块和 inode。
    volumes: BTreeMap<u64, (u64, u64)>,
    // 只记尚未预留的候选；保全同卷原件不增加源内容的占用。
    games_directory_counted: bool,
    resource_directory_counted: bool,
}

impl StageBudget {
    pub(in crate::server::metadata) fn include(&mut self, dir: &File, text: Option<&str>, missing_games: bool) -> io::Result<()> {
        // 整批共用 games 父目录，只有第一份候选承担创建成本。
        let new_games = missing_games && !self.games_directory_counted;
        self.include_candidate(dir, text.map(|text| text.len() as u64), new_games)?;
        self.games_directory_counted |= missing_games;
        Ok(())
    }

    pub(in crate::server::metadata) fn include_candidate(&mut self, dir: &File, size: Option<u64>, new_parent: bool) -> io::Result<()> {
        self.include_files(dir, |files| {
            // 配置原件同卷改名；只有候选和新建的目录消耗额外 inode。
            files.directories(1 + u64::from(new_parent))?;
            if let Some(size) = size {
                files.file(size)?;
            }
            Ok(())
        })
    }

    pub(in crate::server::metadata) fn include_resources(
        &mut self,
        dir: &File,
        missing_root: bool,
        assemble: impl FnOnce(&mut StageFiles) -> io::Result<()>,
    ) -> io::Result<()> {
        let new_root = missing_root && !self.resource_directory_counted;
        self.include_files(dir, |files| {
            files.directories(u64::from(new_root))?;
            assemble(files)
        })?;
        self.resource_directory_counted |= missing_root;
        Ok(())
    }

    fn include_files(&mut self, dir: &File, assemble: impl FnOnce(&mut StageFiles) -> io::Result<()>) -> io::Result<()> {
        let stat = fstatvfs(dir)?;
        if stat.f_frsize == 0 || stat.f_bavail > stat.f_blocks || stat.f_favail > stat.f_files {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "无法核实恢复目标的可用空间"));
        }
        // 同卷累计值只在本次预检成功后推进，失败不计入后续候选。
        let volume = self.volumes.entry(dir.metadata()?.dev()).or_default();
        let mut needed = StageFiles { unit: stat.f_frsize, blocks: volume.0, inodes: volume.1 };
        assemble(&mut needed)?;
        // 部分文件系统不报告 inode 总量。
        if needed.blocks > stat.f_bavail || (stat.f_files != 0 && needed.inodes > stat.f_favail) {
            return Err(full());
        }
        if user_quota(dir).is_some_and(|quota| needed.exceeds_quota(quota)) {
            return Err(io::Error::from_raw_os_error(libc::EDQUOT));
        }
        *volume = (needed.blocks, needed.inodes);
        Ok(())
    }
}

fn full() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOSPC)
}

pub(in crate::server::metadata) struct StageFiles {
    unit: u64,
    blocks: u64,
    inodes: u64,
}
impl StageFiles {
    // 配额以字节报告，而 statvfs 与待写候选以文件系统块计量。
    fn exceeds_quota(&self, (bytes, inodes): (Option<u64>, Option<u64>)) -> bool {
        bytes.is_some_and(|bytes| self.blocks > bytes / self.unit) || inodes.is_some_and(|inodes| self.inodes > inodes)
    }

    pub(in crate::server::metadata) fn file(&mut self, bytes: u64) -> io::Result<()> {
        self.blocks = self.blocks.checked_add(bytes.div_ceil(self.unit)).ok_or_else(full)?;
        self.directories(1)
    }

    pub(in crate::server::metadata) fn directories(&mut self, count: u64) -> io::Result<()> {
        self.inodes = self.inodes.checked_add(count).ok_or_else(full)?;
        Ok(())
    }
}

// Linux quotactl_fd(QCMD(Q_GETQUOTA, USRQUOTA))；只查询本用户，不尝试读取组或项目配额。
#[repr(C)]
#[derive(Default)]
struct UserQuota {
    block_hard: u64,
    block_soft: u64,
    used_bytes: u64,
    inode_hard: u64,
    inode_soft: u64,
    used_inodes: u64,
    block_grace: u64,
    inode_grace: u64,
    valid: u32,
}

fn user_quota(dir: &File) -> Option<(Option<u64>, Option<u64>)> {
    let mut quota = UserQuota::default();
    // SAFETY: Linux if_dqblk 布局；内核只写这一个有效缓冲区，不保留指针。
    let queried =
        unsafe { libc::syscall(libc::SYS_quotactl_fd, dir.as_raw_fd(), 0x80000700_u32, rustix::process::geteuid().as_raw(), &mut quota) };
    if queried != 0 {
        return None; // 无法查询的配额由实际写入裁决。
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    // 硬上限始终生效；软上限只在已报告且宽限期到期时卡住后续分配。
    let bytes = quota_remaining(
        (quota.block_hard.saturating_mul(1024), quota.block_soft.saturating_mul(1024), quota.used_bytes, quota.block_grace),
        (quota.valid, 3, 16),
        now,
    );
    let inodes = quota_remaining((quota.inode_hard, quota.inode_soft, quota.used_inodes, quota.inode_grace), (quota.valid, 12, 32), now);
    Some((bytes, inodes))
}

fn quota_remaining((hard, soft, used, grace): (u64, u64, u64, u64), (valid, fields, time_field): (u32, u32, u32), now: u64) -> Option<u64> {
    if valid & fields != fields {
        return None;
    }
    let hard = (hard != 0).then_some(hard);
    let expired = valid & time_field != 0 && grace != 0 && grace <= now && soft != 0;
    let limit = if expired { Some(hard.map_or(soft, |hard| hard.min(soft))) } else { hard };
    limit.map(|limit| limit.saturating_sub(used))
}
