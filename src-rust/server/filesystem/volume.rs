//! 只从已固定的目录描述符识别文件系统，不用路径或可重新分配的设备号。
use rustix::fs::{StatFs, fstatfs};
use std::{fs::File, io, os::fd::AsRawFd};
use uuid::Uuid;

const EXT: u32 = libc::EXT4_SUPER_MAGIC as u32;
const BTRFS: u32 = libc::BTRFS_SUPER_MAGIC as u32;
const TMPFS: u32 = libc::TMPFS_MAGIC as u32;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn identify(directory: &File) -> io::Result<String> {
    let fs = fstatfs(directory)?;
    match fs.f_type as u32 {
        EXT => Ok(format!("ext:{}", disk_uuid(directory, EXT)?)),
        BTRFS => btrfs_identity(directory, &fs),
        TMPFS => {
            // tmpfs 的 FSID 在本次挂载内有效；重新挂载也不会保留其 inode。
            let [low, high] = fsid(&fs);
            if low == 0 && high == 0 {
                return Err(invalid("固定恢复库所在的 tmpfs 没有可用的 FSID"));
            }
            Ok(format!("tmpfs:{high:08x}{low:08x}"))
        }
        kind => Ok(format!("{kind:x}:{}", disk_uuid(directory, kind)?)),
    }
}

pub(crate) fn verify_original(directory: &File, original: Uuid) -> io::Result<()> {
    // Btrfs 的文件系统 UUID 无法证明旧 inode 属于哪个子卷；tmpfs 没有可持久见证的卷。
    let kind = fstatfs(directory)?.f_type as u32;
    if matches!(kind, BTRFS | TMPFS) {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "无法用文件系统 UUID 证明固定恢复库的原卷"));
    }
    if disk_uuid(directory, kind)? != original {
        return Err(invalid("固定恢复库所在卷的 UUID 不匹配原卷"));
    }
    Ok(())
}

fn disk_uuid(directory: &File, kind: u32) -> io::Result<Uuid> {
    // 通用 Linux ABI 返回一个长度字节和最多 16 字节。只有完整 UUID 才能作为卷见证。
    const GET_UUID: libc::Ioctl = libc::_IOR::<[u8; 17]>(0x15, 0);
    let mut field = [0u8; 17];
    // 安全：缓冲区与 linux/fs.h 的 struct fsuuid2 同形同长，句柄在调用期间保持打开。
    if unsafe { libc::ioctl(directory.as_raw_fd(), GET_UUID, field.as_mut_ptr()) } < 0 {
        let error = io::Error::last_os_error();
        if kind == EXT && matches!(error.raw_os_error(), Some(libc::ENOTTY | libc::EOPNOTSUPP)) {
            return ext_uuid(directory);
        }
        return Err(io::Error::new(error.kind(), format!("无法读取恢复库所在文件系统的稳定 UUID：{error}")));
    }
    if field[0] != 16 {
        return Err(invalid("恢复库所在文件系统未提供完整 UUID"));
    }
    checked_uuid(field[1..].try_into().unwrap())
}

fn ext_uuid(directory: &File) -> io::Result<Uuid> {
    #[repr(C)]
    struct FsUuid {
        length: u32,
        flags: u32,
        bytes: [u8; 16],
    }
    // EXT4_IOC_GETFSUUID 只把柔性数组前的头计入请求编号，从同一 ABI 读取完整而非折叠的 UUID。
    const GET_UUID: libc::Ioctl = libc::_IOR::<[u32; 2]>(b'f' as u32, 44);
    let mut result = FsUuid { length: 16, flags: 0, bytes: [0; 16] };
    // 安全：只在 ext 文件系统上调用，C 布局包含内核需要的头和 16 字节输出区。
    if unsafe { libc::ioctl(directory.as_raw_fd(), GET_UUID, &mut result) } < 0 {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(error.kind(), format!("无法从固定恢复库所在的 ext 卷读取 UUID：{error}")));
    }
    checked_uuid(result.bytes)
}

fn btrfs_identity(directory: &File, fs: &StatFs) -> io::Result<String> {
    const FS_INFO: libc::Ioctl = libc::_IOR::<[u8; 1024]>(0x94, 31);
    const INO_LOOKUP: libc::Ioctl = libc::_IOWR::<[u64; 512]>(0x94, 18);
    let mut info = [0u8; 1024];
    // 安全：BTRFS_IOC_FS_INFO 的参数为 1024 字节；清零表示不请求可选字段。
    if unsafe { libc::ioctl(directory.as_raw_fd(), FS_INFO, info.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let uuid = checked_uuid(info[16..32].try_into().unwrap())?;
    let mut lookup = [0u64; 512];
    // treeid=0、objectid=256 查询当前目录所属子卷，不需要系统管理权限。
    lookup[1] = 256;
    // 安全：BTRFS_IOC_INO_LOOKUP 的参数为两个 u64 和 4080 字节路径缓冲区。
    if unsafe { libc::ioctl(directory.as_raw_fd(), INO_LOOKUP, lookup.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let subvolume = lookup[0];
    // 内核可能为克隆卷分配临时 UUID；其 statfs 不符合普通卷的折叠规则，不能持久化。
    if subvolume == 0 || fsid(fs) != btrfs_fsid(uuid, subvolume) {
        return Err(invalid("固定恢复库所在的 Btrfs 子卷没有可验证的稳定标识"));
    }
    Ok(format!("btrfs:{uuid}:{subvolume}"))
}

fn checked_uuid(bytes: [u8; 16]) -> io::Result<Uuid> {
    let uuid = Uuid::from_bytes(bytes);
    if uuid.is_nil() {
        return Err(invalid("固定恢复库所在卷的 UUID 为空"));
    }
    Ok(uuid)
}

fn fsid(fs: &StatFs) -> [u32; 2] {
    // 安全：Linux 的 fsid_t 在 libc 与 rustix 中均为两个连续的 32 位整数。
    unsafe { std::mem::transmute(fs.f_fsid) }
}

fn btrfs_fsid(uuid: Uuid, subvolume: u64) -> [u32; 2] {
    let bytes = uuid.as_u128();
    let folded = (bytes >> 64) as u64 ^ bytes as u64 ^ subvolume;
    [(folded >> 32) as u32, folded as u32]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn btrfs_fsid_uses_big_endian_uuid_words_and_the_subvolume() {
        let uuid = Uuid::from_u128(0x00112233_44556677_8899aabb_ccddeeff);
        assert_eq!(btrfs_fsid(uuid, 0x00000100_00000200), [0x88888988, 0x88888a88]);
    }
}
