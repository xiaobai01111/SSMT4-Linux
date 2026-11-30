//! DRM 主节点、渲染节点和 PCI 枚举都可能指向同一设备，使用规范化的 sysfs 路径去重。

use super::{Detection, Gpu, attribute, optional};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

/// 连接器也以 card 开头，只有完整的数字后缀才代表 DRM 设备节点。
fn is_drm_node(name: &str) -> bool {
    let number = name.strip_prefix("card").or_else(|| name.strip_prefix("renderD"));
    number.is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

/// 设备别名要解析到内核设备对象，再与 PCI 总线路径比较。
fn drm_device(path: &Path) -> io::Result<Option<PathBuf>> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
    if !is_drm_node(name) {
        return Ok(None);
    }
    physical_path(&path.join("device")).map(Some)
}

/// 热插拔可能让节点在枚举后消失，保留其路径以便调用者识别不完整的快照。
fn physical_path(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// PCI 显示控制器的基础类别为 03。未绑定内核驱动的显卡也可以出现在此总线上。
fn pci_device(path: &Path) -> io::Result<Option<PathBuf>> {
    let class = attribute(&path.join("class"))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{} 缺少 PCI 类别", path.display())))?;
    let code = u32::from_str_radix(class.trim_start_matches("0x"), 16).map_err(io::Error::other)?;
    // PCI 类别码的高字节决定设备大类，低两个字节记录子类和编程接口。
    if code >> 16 == 3 {
        return physical_path(path).map(Some);
    }
    Ok(None)
}

/// 返回目录是否可见。目录存在但为空与整个 sysfs 未挂载的含义不同。
fn collect(root: &Path, identify: fn(&Path) -> io::Result<Option<PathBuf>>, devices: &mut BTreeSet<PathBuf>) -> io::Result<bool> {
    let Some(entries) = optional(root, fs::read_dir(root))? else {
        return Ok(false);
    };
    for entry in entries {
        devices.extend(identify(&entry?.path())?);
    }
    Ok(true)
}

/// 缺少厂商或设备属性很常见，例如平台总线 GPU。已存在但无法解析的属性属于读取错误。
fn pci_id(path: &Path) -> io::Result<Option<u16>> {
    attribute(path)?
        .map(|id| {
            u16::from_str_radix(id.trim_start_matches("0x"), 16)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display())))
        })
        .transpose()
}

/// pci.ids 中单个制表符缩进表示设备，两个制表符表示子系统，二者不可混用。
fn model_from_ids(table: &str, vendor: u16, device: u16) -> Option<String> {
    let vendor = format!("{vendor:04x}  ");
    let device = format!("\t{device:04x}  ");
    // 仅在目标厂商区块中查找，同一个设备号可以由不同厂商复用。
    let mut lines = table.lines();
    lines.find(|s| s.starts_with(&vendor))?;
    lines
        .take_while(|s| s.is_empty() || s.starts_with(['\t', '#']))
        .find_map(|s| s.strip_prefix(&device))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// 分别读取厂商和型号，允许内核仅提供其中一个标识。
fn describe(sysfs: PathBuf, table: &str) -> io::Result<Gpu> {
    let vendor_id = pci_id(&sysfs.join("vendor"))?;
    let device_id = pci_id(&sysfs.join("device"))?;
    // 内核给出的产品名优先；仅在厂商和设备 ID 同时精确匹配时采用本机数据库。
    let model = attribute(&sysfs.join("product_name"))?.or_else(|| model_from_ids(table, vendor_id?, device_id?));
    // PCI_SLOT_NAME 由内核提供，用于将同型号的多个 Vulkan 驱动准确关联到物理插槽。
    let pci_slot =
        attribute(&sysfs.join("uevent"))?.and_then(|s| s.lines().find_map(|line| line.strip_prefix("PCI_SLOT_NAME=").map(str::to_owned)));
    Ok(Gpu { pci_slot, sysfs, vendor_id, device_id, model })
}

/// 找到设备即可列入清单。判定未发现 GPU 则需要 DRM 和 PCI 两个来源都可见。
fn inventory(sys: &Path, tables: &[&Path]) -> io::Result<Detection<Vec<Gpu>>> {
    // 先登记可用 DRM 节点，再补上只在 PCI 总线上可见的显示控制器。
    let mut paths = BTreeSet::new();
    let drm = collect(&sys.join("class/drm"), drm_device, &mut paths)?;
    let pci = collect(&sys.join("bus/pci/devices"), pci_device, &mut paths)?;
    if paths.is_empty() {
        return Ok(if drm && pci {
            Detection::Unavailable("可见 DRM 和 PCI 设备中未发现 GPU".into())
        } else {
            Detection::Unknown("sysfs 枚举来源不完整，无法确认是否有 GPU".into())
        });
    }
    // 同一份型号表只读取一次。系统没有提供时仍能返回原始 ID。
    let table = tables.iter().find_map(|p| optional(p, fs::read_to_string(p)).transpose()).transpose()?.unwrap_or_default();
    let devices = paths.into_iter().map(|path| describe(path, &table)).collect::<io::Result<_>>()?;
    Ok(Detection::Detected(devices))
}

pub(super) fn detect(sys: &Path, tables: &[&Path]) -> Detection<Vec<Gpu>> {
    match inventory(sys, tables) {
        Ok(result) => result,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Detection::Unknown(e.to_string()),
        Err(e) => Detection::Error(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::write_fixture;
    use super::*;
    use std::os::unix::fs::symlink;

    /// 造出真实的符号链接，以覆盖 DRM 别名、PCI 总线以及同型号的不同插槽。
    #[test]
    fn merges_drm_aliases_without_merging_identical_pci_devices() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let sys = tmp.path();
        let drm = sys.join("class/drm");
        for name in ["card0", "renderD128", "card0-HDMI-A-1"] {
            fs::create_dir_all(drm.join(name))?;
        }
        for slot in ["0000:01:00.0", "0000:02:00.0"] {
            let path = sys.join("bus/pci/devices").join(slot);
            fs::create_dir_all(&path)?;
            write_fixture(&path.join("class"), "0x030000")?;
            write_fixture(&path.join("vendor"), "0x1234")?;
            write_fixture(&path.join("device"), "0xabcd")?;
        }
        let first = sys.join("bus/pci/devices/0000:01:00.0");
        for node in ["card0", "renderD128"] {
            symlink(&first, drm.join(node).join("device"))?;
        }
        let ids = sys.join("pci.ids");
        write_fixture(&ids, "1234  Vendor\n\tabcd  Known GPU\n")?;
        let Detection::Detected(gpus) = detect(sys, &[&ids]) else { panic!("应检测到两张显卡") };
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].sysfs, first);
        assert!(gpus.iter().all(|g| g.vendor_id == Some(0x1234) && g.device_id == Some(0xabcd)));
        assert_eq!(gpus[1].model.as_deref(), Some("Known GPU"));
        Ok(())
    }

    /// 子系统编号和下一个厂商的设备即便数值相同也不能借用其产品名。
    #[test]
    fn resolves_models_only_in_the_matching_vendor_block() {
        let ids = "1234  Vendor\n\t0001  Other\n\t\tabcd  Extra\n5678  Next\n\tabcd  Different GPU\n";
        assert_eq!(model_from_ids(ids, 0x1234, 0xabcd), None);
        assert_eq!(model_from_ids(ids, 0x5678, 0xabcd).as_deref(), Some("Different GPU"));
    }

    /// 空目录可以给出有范围的否定结论。无 ID 的 DRM 平台设备仍有可信物理路径。
    #[test]
    fn distinguishes_absent_incomplete_and_unreadable_devices() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let sys = tmp.path();
        assert!(matches!(detect(sys, &[]), Detection::Unknown(_)));
        fs::create_dir_all(sys.join("bus/pci/devices"))?;
        let drm = sys.join("class/drm");
        fs::create_dir_all(&drm)?;
        assert!(matches!(detect(sys, &[]), Detection::Unavailable(_)));
        let dev = drm.join("card2/device");
        fs::create_dir_all(&dev)?;
        assert!(matches!(detect(sys, &[]), Detection::Detected(g) if g[0].model.is_none() && g[0].vendor_id.is_none()));
        // 无法读取的属性不能作为厂商未知被吞掉。
        fs::create_dir(dev.join("vendor"))?;
        assert!(matches!(detect(sys, &[]), Detection::Error(e) if e.contains("vendor")));
        Ok(())
    }
}
