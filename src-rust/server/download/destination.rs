//! Linux 对叶名的等价规则取决于目标目录。无法证明按字节比较时同目录按任务 ID 排队。

use super::TaskId;
use super::storage::Identity;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;

/// 只在已核实名字规则的卷开放同目录并发。查询始终作用于固定的父目录 FD。
pub(super) fn parallel_names(directory: &File) -> bool {
    let Ok(info) = rustix::fs::fstatfs(directory) else {
        return false;
    };
    let flags = rustix::fs::ioctl_getflags(directory).ok();
    byte_names(info.f_type as u64, flags.map(|value| value.bits()))
}

// linux/magic.h 和 linux/fs.h 分别定义这些文件系统编号与目录大小写折叠标记。
fn byte_names(magic: u64, flags: Option<u32>) -> bool {
    const EXT_SUPER_MAGIC: u64 = 0xef53;
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    const FS_CASEFOLD_FL: u32 = 0x4000_0000;
    matches!(magic, EXT_SUPER_MAGIC | TMPFS_MAGIC) && flags.is_some_and(|value| value & FS_CASEFOLD_FL == 0)
}

/// 发生发布冲突时仍保留占用，防止后来的别名任务绕过未决记录。
#[derive(Default)]
pub(super) struct DirectoryTurns(BTreeMap<Identity, BTreeSet<TaskId>>);

impl DirectoryTurns {
    pub(super) fn hold(&mut self, parent: Identity, id: TaskId) {
        // 同一任务的重入登记不改变原派工顺序。
        self.0.entry(parent).or_default().insert(id);
    }

    pub(super) fn first(&self, parent: Identity, id: TaskId) -> bool {
        self.0.get(&parent).and_then(BTreeSet::first) == Some(&id)
    }

    /// 只在终态已释放目标占用后移除记录。一个磁盘目录不阻塞另一个目录。
    pub(super) fn release(&mut self, parent: Identity, id: TaskId) {
        if let std::collections::btree_map::Entry::Occupied(mut turn) = self.0.entry(parent) {
            let ids = turn.get_mut();
            let released = ids.remove(&id);
            if released && ids.is_empty() {
                turn.remove_entry();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn casefold_unknown_volume_and_failed_flag_queries_require_serial_names() {
        // tmpfs 和 ext 系列也只接受明确读到无折叠标记的目录。
        assert!(byte_names(0xef53, Some(0x80000)));
        assert!(byte_names(0x0102_1994, Some(0)));
        assert!(!byte_names(0xef53, Some(0x4000_0000)));
        assert!(!byte_names(0xef53, None));
        assert!(!byte_names(0x4d44, Some(0)));
    }

    #[test]
    fn only_the_oldest_held_name_in_each_uncertain_directory_gets_a_turn() {
        let (parent, other) = ((1, 10), (1, 11));
        let mut turns = DirectoryTurns::default();
        // 恢复记录的枚举次序不能让后来登记的任务抢到写权。
        turns.hold(parent, TaskId(2));
        turns.hold(parent, TaskId(1));
        turns.hold(other, TaskId(3));
        assert!(!turns.first(parent, TaskId(2)));
        assert!(turns.first(other, TaskId(3)));
        turns.release(parent, TaskId(1));
        assert!(turns.first(parent, TaskId(2)));
    }
}
