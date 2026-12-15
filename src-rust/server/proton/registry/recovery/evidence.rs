//! 设备号不是卷身份；只在原卷上重解释已登记设备号，且仍须核对两个原件。
use super::{Kind, Record, Row, conflict, match_key};
use crate::server::{
    filesystem::{mount_id, open_existing, storage_volume},
    metadata,
    proton::{adoption, layout, library::Receipt},
};
use serde::Deserialize;
use serde_json::Value;
use std::{fs::File, io, os::unix::fs::MetadataExt, path::Path};

const VOLUME: &str = "dataRecovery.reason.componentVolume";
const DIRECTORY: &str = "dataRecovery.reason.componentDirectory";
const RECEIPT: &str = "dataRecovery.reason.componentReceipt";

// 页面按原因定位卷、目录或收据；原始 I/O 错误仍保留在因果链中。
#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub(super) struct IdentityIssue {
    reason: &'static str,
    #[source]
    cause: Option<io::Error>,
}

impl IdentityIssue {
    // 业务操作可沿 source 排查读错；报告只发布稳定原因键。
    fn wrap(reason: &'static str) -> impl FnOnce(io::Error) -> io::Error {
        move |cause| io::Error::new(cause.kind(), Self { reason, cause: Some(cause) })
    }

    fn mismatch(reason: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, Self { reason, cause: None })
    }
}

// 数据根无法安全固定时尚不能定位到任何组件，不把这类错误报成收据缺失。
pub(super) fn data_root(data: &Path) -> io::Result<File> {
    open_existing(data).map_err(IdentityIssue::wrap(VOLUME))
}

// 核对一直使用沿冻结路径打开的目录和收据，不靠再次解析绝对路径判断对象身份。
pub(super) struct Site {
    tree: File,
    identity: [u64; 4],
    mount: u64,
}

impl Site {
    pub(super) fn pin(data: &File, kind: Kind, row: &Row) -> io::Result<Self> {
        if !row.valid() {
            return Err(conflict());
        }
        let tree = open_tree(data, kind, row).map_err(IdentityIssue::wrap(DIRECTORY))?;
        let identity = metadata::installs::disk_identity(&tree).map_err(IdentityIssue::wrap(DIRECTORY))?;
        let mount = mount_id(&tree).map_err(IdentityIssue::wrap(VOLUME))?;
        Ok(Self { tree, identity, mount })
    }

    pub(super) fn require_device(&self, (path, data): (&Path, &File), saved: Option<u64>) -> io::Result<()> {
        let live = self.identity[0];
        let (device, mount) = data_binding(data).map_err(IdentityIssue::wrap(VOLUME))?;
        let original_mount = mount == self.mount && device == live;
        // 单独挂载的类别仍可核对原设备号，但不能借用数据根的见证。
        let devices =
            if original_mount { storage_volume::registered_devices(path, data).map_err(IdentityIssue::wrap(VOLUME))? } else { None };
        let Some(old) = saved.filter(|&old| old != live) else { return Ok(()) };
        if !original_mount {
            return Err(IdentityIssue::mismatch(VOLUME));
        }
        // 下载宿主尚未启动时，同根同挂载的已认证固定库也能提供原编号。
        if devices.is_some_and(|set| set.contains(&old)) || fixed_device(path, data)? == Some(old) {
            return Ok(());
        }
        Err(IdentityIssue::mismatch(VOLUME))
    }

    fn receipt(&self, kind: Kind, row: &Row) -> io::Result<(Receipt, [u64; 4])> {
        let (receipt, marker) = adoption::registered_evidence(kind, &self.tree, row).map_err(IdentityIssue::wrap(RECEIPT))?;
        let identity = metadata::installs::disk_identity(&marker).map_err(IdentityIssue::wrap(RECEIPT))?;
        // 不能用绑定挂载的另一份有效收据替代随发布树保存的原件。
        if identity[0] != self.identity[0] || mount_id(&marker).map_err(IdentityIssue::wrap(RECEIPT))? != self.mount {
            return Err(IdentityIssue::mismatch(RECEIPT));
        }
        Ok((receipt, identity))
    }

    // v1 内容仍记录活跃设备号；兼容旧号只在比对时发生。
    pub(super) fn record(&self, kind: Kind, row: &Row) -> io::Result<Record> {
        let (receipt, marker) = self.receipt(kind, row)?;
        Ok(Record {
            format_version: 1,
            component: kind,
            receipt,
            family_dir: row.family_dir.clone(),
            version_dir: row.version_dir.clone(),
            family_id: row.family_id.clone(),
            package: row.package_type.clone(),
            tree: self.identity,
            marker,
        })
    }

    pub(super) fn verify(&self, data: (&Path, &File), saved: &Record, row: &Row) -> io::Result<[u64; 4]> {
        self.require_device(data, Some(saved.tree[0]))?;
        if self.identity[1..] != saved.tree[1..] {
            return Err(IdentityIssue::mismatch(DIRECTORY));
        }
        let (receipt, marker) = self.receipt(saved.component, row)?;
        // 旧设备号同时约束目录和收据；同一卷不等于同一 inode 或创建时间。
        if saved.marker[0] != saved.tree[0] || marker[1..] != saved.marker[1..] || receipt != saved.receipt {
            return Err(IdentityIssue::mismatch(RECEIPT));
        }
        Ok(marker)
    }
}

// 顶层类别允许独立挂载，其家族和版本不能跨进链接或另一挂载。
fn open_tree(data: &File, kind: Kind, row: &Row) -> io::Result<File> {
    let library = layout::root_dir(data, kind.installed_directory())?;
    let family = layout::local_dir(&library, &row.family_dir)?;
    layout::local_dir(&family, &row.version_dir)
}

// 挂载 ID 只约束本次已打开的描述符；它不是跨启动的卷见证。
fn data_binding(data: &File) -> io::Result<(u64, u64)> {
    Ok((data.metadata()?.dev(), mount_id(data)?))
}

fn fixed_device(path: &Path, data: &File) -> io::Result<Option<u64>> {
    metadata::registered_download_device(path, data).map_err(IdentityIssue::wrap(VOLUME))
}

pub(super) fn observed(data: &Path, kind: Kind, row: &Row) -> io::Result<Record> {
    let directory = data_root(data)?;
    let site = Site::pin(&directory, kind, row)?;
    // 原件在同一个数值设备上也必须检查是否有已登记的相反证明。
    site.require_device((data, &directory), None)?;
    site.record(kind, row)
}

// 冻结的目录名、包类型和收据等逻辑字段都不允许跟着卷号调整。
fn same_fields(actual: &Value, trusted: &Value) -> bool {
    let (Some(now), Some(old)) = (actual.as_object(), trusted.as_object()) else { return false };
    now.len() == old.len() && now.iter().all(|(key, value)| matches!(key.as_str(), "tree" | "marker") || old.get(key) == Some(value))
}

// 不改写可信头。即使逻辑值相同，也只能把与固定句柄读数一致的现场判为同一代。
pub(crate) fn unchanged_after_renumbering(data: &Path, key: &str, (actual, trusted): (&Value, &Value)) -> io::Result<bool> {
    if !same_fields(actual, trusted) {
        return Ok(false);
    }
    let tree = <[u64; 4]>::deserialize(&actual["tree"])?;
    let marker = <[u64; 4]>::deserialize(&actual["marker"])?;
    let trusted = match_key(key, trusted)?;
    if tree[0] == trusted.tree[0] && marker[0] == trusted.marker[0] {
        return Ok(false);
    }
    let directory = data_root(data)?;
    let row = trusted.row();
    let site = Site::pin(&directory, trusted.component, &row)?;
    let live_marker = site.verify((data, &directory), &trusted, &row)?;
    Ok(site.identity == tree && live_marker == marker)
}
