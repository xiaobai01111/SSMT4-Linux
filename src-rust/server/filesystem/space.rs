//! fstatvfs 使用已打开的目标句柄；块计数以 f_frsize 为单位。

use super::{Root, Space};
use rustix::fs::{OFlags, StatVfsMountFlags, fstatvfs};
use std::{fs::File, io, path::Path};

/// 以固定句柄所在的挂载为准，不能用文件权限位代替挂载属性。
pub(super) fn read_only_mount(entry: &File) -> io::Result<bool> {
    Ok(fstatvfs(entry)?.f_flag.contains(StatVfsMountFlags::RDONLY))
}

/// 检查实际写入目录，不用父卷代替嵌套挂载。检查通过不代表之后的写入一定成功。
pub(crate) fn ensure_writable_mount(parent: &File) -> io::Result<()> {
    if read_only_mount(parent)? {
        return Err(rustix::io::Errno::ROFS.into());
    }
    Ok(())
}

/// 换算溢出显式报错，截断会让同一设备的总量与可用量失去可比性。
fn bytes(blocks: u64, unit: u64) -> io::Result<u64> {
    blocks.checked_mul(unit).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "文件系统容量超过 u64 字节范围"))
}

/// 无效计数不能当作充足空间，例如有些文件系统会以无符号数报告负可用量。
fn capacity(blocks: u64, available: u64, unit: u64) -> io::Result<Space> {
    if unit == 0 || available > blocks {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "文件系统报告了无效容量"));
    }
    Ok(Space { total_bytes: bytes(blocks, unit)?, available_bytes: bytes(available, unit)? })
}

/// 查询具体目标所在挂载点。路径无法访问时不回退到上级挂载点。
pub(super) fn query_space(root: &Root, target: &Path) -> io::Result<Space> {
    let entry = root.open_relative(root.relative(target)?, OFlags::PATH)?;
    directory_space(&entry)
}

/// 已持有目录时直接在该句柄上核实空间，避免重复按路径打开。
pub(crate) fn directory_space(entry: &File) -> io::Result<Space> {
    let stat = fstatvfs(entry)?;
    // f_bfree 包含保留块；规划普通用户的写入只能使用 f_bavail。
    capacity(stat.f_blocks, stat.f_bavail, stat.f_frsize)
}

#[cfg(test)]
mod tests {
    use super::super::temp_root;
    use super::*;

    /// 相等时满足需求，零可用时只能满足零字节请求。
    #[test]
    fn checks_available_bytes_including_exact_and_empty_boundaries() -> io::Result<()> {
        let snapshot = capacity(100, 3, 4096)?;
        assert_eq!(snapshot.total_bytes, 409600);
        assert_eq!(snapshot.available_bytes, 12288);
        assert!(snapshot.has_enough_space(1));
        assert!(snapshot.has_enough_space(12288));
        assert!(!snapshot.has_enough_space(12289));
        let empty = capacity(100, 0, 4096)?;
        assert!(empty.has_enough_space(0));
        assert!(!empty.has_enough_space(1));
        Ok(())
    }

    /// 卷容量可以恰好等于 u64 上界；下一次乘法超过上界才算溢出。
    #[test]
    fn detects_overflow_and_invalid_filesystem_counts() -> io::Result<()> {
        assert!(capacity(u64::MAX, u64::MAX, 1)?.has_enough_space(u64::MAX));
        for args in [(u64::MAX, 1, 2), (8, 9, 1), (1, 1, 0)] {
            assert_eq!(capacity(args.0, args.1, args.2).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        Ok(())
    }

    /// 缺失和非目录分别传播系统错误；查询不能为计划中的文件创建占位条目。
    #[test]
    fn queries_existing_targets_and_keeps_lookup_errors() -> io::Result<()> {
        let (temp, root) = temp_root()?;
        let target = tempfile::NamedTempFile::new_in(temp.path())?;
        let space = root.filesystem_space(target.path())?;
        assert_eq!(space.total_bytes, root.filesystem_space(Path::new("."))?.total_bytes);
        assert!(space.available_bytes <= space.total_bytes);
        let missing = root.filesystem_space(Path::new("planned")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let invalid = root.filesystem_space(&target.path().join("child")).unwrap_err();
        assert_eq!(invalid.kind(), io::ErrorKind::NotADirectory);
        Ok(())
    }
}
