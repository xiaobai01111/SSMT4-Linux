//! 受管数据根的卷见证独立于任务回执；重启只解释曾在原卷上观测到的设备号。
use super::{UserDirs, descriptor, locations::open_control, mount_id, open_existing, storage_base, volume};
use crate::{checksum::hex, server::task_cache};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{PoisonError, RwLock},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Witness {
    volume: String,
    inode: u64,
    devices: BTreeSet<u64>,
}

impl Witness {
    fn verify(&self, inode: u64, volume: &str) -> io::Result<()> {
        if self.inode != inode || self.volume != volume {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "下载数据根不在已登记的原卷或目录上"));
        }
        Ok(())
    }
}

// 布局索引在固定目录；授权迁移到另一数据根不会把旧卷见证复制过去。
fn marker(path: &Path) -> String {
    format!("download-volume-{}", hex(Sha256::digest(path.as_os_str().as_bytes())))
}

fn control() -> io::Result<File> {
    open_control(&open_existing(&storage_base()?)?)
}

fn read_witness(path: &Path) -> io::Result<Option<Witness>> {
    match control() {
        Ok(control) => task_cache::load(&control, marker(path).as_ref()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 只有完成复制校验的布局迁移才可撤掉目标旧见证；离线或换卷不能清除此文件。
pub(super) fn reset_destination(control: &File, path: &Path) -> io::Result<()> {
    task_cache::remove_at(control, &marker(path))
}

struct Mounted {
    path: PathBuf,
    // 保持数据根及其挂载存活；不能拿曾用过的实时设备号匹配其他挂载。
    _directory: File,
    mount: u64,
    device: u64,
    witness: Witness,
}

impl Mounted {
    fn bind((path, directory): (PathBuf, File), witness: Option<Witness>, volume: String) -> io::Result<Self> {
        let info = directory.metadata()?;
        let witness = match witness {
            None => Witness { volume, inode: info.ino(), devices: BTreeSet::new() },
            Some(witness) => {
                witness.verify(info.ino(), &volume)?;
                witness
            }
        };
        Ok(Self { path, mount: mount_id(&directory)?, device: info.dev(), _directory: directory, witness })
    }

    fn load(path: PathBuf) -> io::Result<Option<Self>> {
        let Some(witness) = read_witness(&path)? else { return Ok(None) };
        let directory = open_existing(&path)?;
        let identity = volume::identify(&directory)?;
        Self::bind((path, directory), Some(witness), identity).map(Some)
    }

    fn accepts(&self, file: &File, (device, saved): (u64, u64)) -> io::Result<bool> {
        if device != self.device || !self.witness.devices.contains(&saved) || mount_id(file)? != self.mount {
            return Ok(false);
        }
        // 只迁用本布局的凭据；同一文件系统上的任意外部下载目标不借用此授权。
        Ok(fs::read_link(descriptor(file))?.starts_with(&self.path))
    }
}

static ACTIVE: RwLock<Option<Mounted>> = RwLock::new(None);

// 活动下载宿主已持有过核验的根；高频记录不必每一块重读控制索引。
pub(crate) fn with_data_path<T>(path: &Path, use_directory: impl FnOnce(&File, &Path) -> T) -> Option<T> {
    let active = ACTIVE.read().unwrap_or_else(PoisonError::into_inner);
    let mounted = active.as_ref()?;
    let relative = path.strip_prefix(&mounted.path).ok()?;
    Some(use_directory(&mounted._directory, relative))
}

/// 下载锁持有期间固定同一数据根；单独的只读助手从磁盘读取已签发的见证。
// 绑定先于宿主对账，解除先于锁释放；其他进程不继承这里的实测挂载号。
pub(crate) struct Lease;
impl Drop for Lease {
    fn drop(&mut self) {
        *ACTIVE.write().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

pub(crate) fn register(path: PathBuf, directory: File, previous: Option<u64>) -> io::Result<Option<Lease>> {
    let control = control()?;
    let name = marker(&path);
    let current: Option<Witness> = task_cache::load(&control, name.as_ref())?;
    let volume = match volume::identify(&directory) {
        Ok(volume) => volume,
        // 未签发见证的文件系统若不提供稳定标识，继续采用原设备号检查。
        Err(_) if current.is_none() => return Ok(None),
        Err(error) => return Err(error),
    };
    // 先核对原卷和根 inode，再记录实测编号，不改写任何已冻结的回执。
    let mut mounted = Mounted::bind((path, directory), current, volume)?;
    let mut changed = mounted.witness.devices.insert(mounted.device);
    // 与固定库同根同挂载时，已独立认证的 v2 标记也能证明升级前的下载设备号。
    if let Some(saved) = previous {
        changed |= mounted.witness.devices.insert(saved);
    }
    if changed {
        task_cache::save(&control, name.as_ref(), &mounted.witness)?;
    }
    *ACTIVE.write().unwrap_or_else(PoisonError::into_inner) = Some(mounted);
    Ok(Some(Lease))
}

// 只读已签发的见证；调用方仍须用打开的句柄确认对象在同一挂载及设备上。
pub(crate) fn registered_devices(path: &Path, directory: &File) -> io::Result<Option<BTreeSet<u64>>> {
    let Some(witness) = read_witness(path)? else { return Ok(None) };
    witness.verify(directory.metadata()?.ino(), &volume::identify(directory)?)?;
    Ok(Some(witness.devices))
}

// 旧库的自动迁移只能用先前已签发的见证，不登记当下的设备号来补证。
pub(crate) fn proves_renumbering(data: PathBuf, file: &File, saved: u64) -> io::Result<bool> {
    let device = file.metadata()?.dev();
    if device == saved {
        return Ok(false);
    }
    saved_alias(data, file, (device, saved))
}

fn saved_alias(data: PathBuf, file: &File, devices: (u64, u64)) -> io::Result<bool> {
    Mounted::load(data)?.map_or(Ok(false), |mounted| mounted.accepts(file, devices))
}

fn alias(file: &File, device: u64, saved: u64) -> io::Result<bool> {
    let active = ACTIVE.read().unwrap_or_else(PoisonError::into_inner);
    if let Some(mounted) = &*active {
        return mounted.accepts(file, (device, saved));
    }
    drop(active);
    // 例如独立向导进程只读原卷证明，不参与签发或改变活跃布局。
    let data = UserDirs::current()?.data_dir();
    if !fs::read_link(descriptor(file))?.starts_with(&data) {
        return Ok(false);
    }
    saved_alias(data, file, (device, saved))
}

pub(crate) fn same_device(file: &File, saved: u64) -> io::Result<bool> {
    let device = file.metadata()?.dev();
    Ok(device == saved || alias(file, device, saved)?)
}

pub(crate) fn matches(file: &File, (saved, inode): (u64, u64)) -> io::Result<bool> {
    let info = file.metadata()?;
    Ok(info.ino() == inode && (info.dev() == saved || alias(file, info.dev(), saved)?))
}

pub(crate) fn matches_packed(file: &File, expected: [u8; 16]) -> io::Result<bool> {
    matches(file, unpack(expected))
}

// 兼容未写入稳定卷字段的原 16 字节日志，不更改持久化字节序。
pub(crate) fn unpack(expected: [u8; 16]) -> (u64, u64) {
    let mut device = [0; 8];
    let mut inode = [0; 8];
    device.copy_from_slice(&expected[..8]);
    inode.copy_from_slice(&expected[8..]);
    (u64::from_le_bytes(device), u64::from_le_bytes(inode))
}

// 占用表只用实时键避免两项下载撞到同一目的地；真正打开时仍须核对 FD。
pub(crate) fn live_device(path: &Path, saved: u64) -> u64 {
    let active = ACTIVE.read().unwrap_or_else(PoisonError::into_inner);
    let Some(mounted) = active.as_ref().filter(|m| m.device != saved && path.starts_with(&m.path) && m.witness.devices.contains(&saved))
    else {
        return saved;
    };
    // 目标父目录可能是同路径下的另一个挂载；此时不能重排它的占用。
    let on_original_mount = open_existing(path).and_then(|parent| mount_id(&parent)).is_ok_and(|id| id == mounted.mount);
    if on_original_mount { mounted.device } else { saved }
}
