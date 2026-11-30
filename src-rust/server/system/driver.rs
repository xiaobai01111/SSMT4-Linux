//! 内核的已绑定驱动与物理设备公开的 Vulkan 驱动来自两个独立来源。

use super::{Detection, DriverReport, Gpu, KernelDriver, UserBinding, VulkanDevice, VulkanInfo, attribute, optional};
use ash::vk::DriverId;
use std::borrow::Cow;
use std::{fs, io, path::Path};

/// sysfs 的 driver 是已绑定驱动的链接。
/// 设备已消失时不能据此断言它没有驱动。
fn kernel_binding(device: &Path) -> io::Result<Detection<KernelDriver>> {
    let link = device.join("driver");
    let Some(target) = optional(&link, fs::read_link(&link))? else {
        return Ok(if device.try_exists()? {
            Detection::Unavailable("GPU 未绑定内核驱动".into())
        } else {
            Detection::Unknown("GPU 已从 sysfs 消失".into())
        });
    };
    // sysfs 驱动链接的最后一级是内核注册名，与模块名不一定相同。
    let Some(name) = target.file_name().and_then(|s| s.to_str()) else {
        return Ok(Detection::Unknown("内核驱动链接未提供可识别的名称".into()));
    };
    // 模块可能内建或没有公开版本，不能拿运行内核的版本代替。
    let version = attribute(&link.join("module/version")).map_err(|e| e.to_string());
    Ok(Detection::Detected(KernelDriver { name: name.into(), version }))
}

/// 单个设备的读取错误不会截断其余设备的驱动报告。
fn bound_driver(gpu: &Gpu) -> (&Gpu, Detection<KernelDriver>) {
    let driver = kernel_binding(&gpu.sysfs).unwrap_or_else(|e| Detection::Error(e.to_string()));
    (gpu, driver)
}

/// 内核未提供或 Vulkan 未公开插槽时，仍然保留用户态驱动，但无法建立物理关联。
fn user_binding<'a>(device: &'a VulkanDevice, gpus: &[Gpu]) -> UserBinding<'a> {
    // 同型号显卡共享厂商和设备 ID，完整的 PCI 插槽地址才能区分这些卡。
    let kernel_index = device.pci_slot.as_deref().and_then(|slot| gpus.iter().position(|g| g.pci_slot.as_deref() == Some(slot)));
    UserBinding { device, kernel_index }
}

impl<'a> DriverReport<'a> {
    /// 关联结果直接借用同一次检测所得的设备，缺失和错误各自保留原原因。
    fn map_source<T, U>(source: &'a Detection<T>, f: impl FnOnce(&'a T) -> U) -> Detection<U> {
        match source {
            Detection::Detected(value) => Detection::Detected(f(value)),
            Detection::Unavailable(why) => Detection::Unavailable(why.clone()),
            Detection::Unknown(why) => Detection::Unknown(why.clone()),
            Detection::Error(why) => Detection::Error(why.clone()),
        }
    }

    /// 两个来源独立保留错误，软件 ICD 也有可查询的设备与驱动信息。
    pub(super) fn from_sources(gpus: &'a Detection<Vec<Gpu>>, vulkan: &'a VulkanInfo) -> Self {
        let kernel = Self::map_source(gpus, |list| list.iter().map(bound_driver).collect());
        let available = gpus.value().map(Vec::as_slice).unwrap_or_default();
        let userspace = Self::map_source(&vulkan.devices, |devices| devices.iter().map(|device| user_binding(device, available)).collect());
        Self { kernel, userspace }
    }
}

/// 驱动 ID 是 Vulkan 注册表的稳定整数；
/// 在编译期按名称建索引，不依赖表项的书写顺序。
const PROVIDERS: [Option<&str>; DriverId::MESA_AGXV.as_raw() as usize + 1] = {
    use DriverId as Id;
    let entries = [
        (Id::MESA_RADV, "Mesa"),
        (Id::INTEL_OPEN_SOURCE_MESA, "Mesa"),
        (Id::MESA_LLVMPIPE, "Mesa"),
        (Id::MESA_TURNIP, "Mesa"),
        (Id::MESA_V3DV, "Mesa"),
        (Id::MESA_PANVK, "Mesa"),
        (Id::MESA_VENUS, "Mesa"),
        (Id::MESA_DOZEN, "Mesa"),
        (Id::MESA_NVK, "Mesa"),
        (Id::IMAGINATION_OPEN_SOURCE_MESA, "Mesa"),
        (Id::MESA_AGXV, "Mesa"),
        (Id::AMD_PROPRIETARY, "AMD"),
        (Id::AMD_OPEN_SOURCE, "AMD"),
        (Id::NVIDIA_PROPRIETARY, "NVIDIA"),
        (Id::INTEL_PROPRIETARY_WINDOWS, "Intel"),
        (Id::GOOGLE_SWIFTSHADER, "Google"),
        (Id::GGP_PROPRIETARY, "Google"),
        (Id::IMAGINATION_PROPRIETARY, "Imagination Technologies"),
        (Id::QUALCOMM_PROPRIETARY, "Qualcomm"),
        (Id::ARM_PROPRIETARY, "Arm"),
        (Id::BROADCOM_PROPRIETARY, "Broadcom"),
        (Id::MOLTENVK, "MoltenVK"),
        (Id::COREAVI_PROPRIETARY, "CoreAVI"),
        (Id::JUICE_PROPRIETARY, "Juice Technologies"),
        (Id::VERISILICON_PROPRIETARY, "VeriSilicon"),
        (Id::SAMSUNG_PROPRIETARY, "Samsung"),
    ];
    let mut providers = [None; Id::MESA_AGXV.as_raw() as usize + 1];
    let mut i = 0;
    while i < entries.len() {
        let (id, provider) = entries[i];
        providers[id.as_raw() as usize] = Some(provider);
        i += 1;
    }
    providers
};

/// 仅解码已知的位布局，未识别的实现保留原始整数，不能将它当作 API 版本。
fn numeric_release(source: Option<&str>, raw: u32) -> Option<Cow<'static, str>> {
    if raw == 0 {
        return None;
    }
    let label = match source {
        Some("Mesa") => format!("{}.{}.{}", raw >> 22, raw >> 12 & 1023, raw & 4095),
        Some("NVIDIA") => format!("{}.{}.{}.{}", raw >> 22, raw >> 14 & 255, raw >> 6 & 255, raw & 63),
        _ => format!("0x{raw:08x}"),
    };
    Some(Cow::Owned(label))
}

impl VulkanDevice {
    /// Mesa 报告的发行版本可带构建标识；NVIDIA 则用 10/8/8/6 位编码四个版本分量。
    pub(super) fn driver_release(&self) -> (Option<&'static str>, Option<Cow<'_, str>>) {
        let driver = self.driver.value();
        // 负数和新增 ID 都无法命中，不猜测硬件厂商或发行版软件包维护者。
        let id = driver.map_or(0, |d| d.id as usize);
        let source = PROVIDERS.get(id).copied().flatten();
        // Mesa 的正式发行号可能含有数字编码中没有的开发版后缀，优先保留原文。
        if source == Some("Mesa")
            && let Some(text) = driver.and_then(|d| d.info.as_deref()).filter(|s| s.starts_with("Mesa "))
        {
            return (source, Some(Cow::Borrowed(text)));
        }
        (source, numeric_release(source, self.raw_driver_version))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ApiVersion, UserDriver, VulkanDevice, write_fixture};
    use super::*;
    use std::{os::unix::fs::symlink, path::PathBuf};

    /// 驱动版本只从已绑定模块读取，模块缺少 version 时仍可报告驱动名称。
    #[test]
    fn kernel_name_version_absence_and_read_errors_are_distinct() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let device = dir.path().join("gpu");
        assert!(matches!(kernel_binding(&device)?, Detection::Unknown(_)));
        // 设备从未出现和设备存在但没有绑定驱动是两种不同的结论。
        fs::create_dir(&device)?;
        assert!(matches!(kernel_binding(&device)?, Detection::Unavailable(_)));
        let driver = dir.path().join("example");
        fs::create_dir_all(driver.join("module"))?;
        symlink(&driver, device.join("driver"))?;
        let path = driver.join("module/version");
        // 同一设备先验证缺省版本，再模拟模块公开带换行的版本字符串。
        for version in [None, Some("1.2.3")] {
            if let Some(value) = version {
                write_fixture(&path, &format!("{value}\n"))?;
            }
            let expected = KernelDriver { name: "example".into(), version: Ok(version.map(str::to_owned)) };
            assert_eq!(kernel_binding(&device)?, Detection::Detected(expected));
        }
        // 版本路径存在却指向目录时应保留系统错误，不能将它当成缺少版本号。
        fs::remove_file(&path)?;
        fs::create_dir(path)?;
        let Detection::Detected(bound) = kernel_binding(&device)? else {
            panic!("版本异常不应影响已绑定的内核驱动名称");
        };
        assert_eq!(bound.name, "example");
        assert!(bound.version.is_err());
        Ok(())
    }

    /// 两个 GPU 只在插槽和 sysfs 路径上不同，模拟相同型号的多卡机器。
    fn gpu(slot: &str) -> Gpu {
        Gpu { sysfs: PathBuf::from(slot), pci_slot: Some(slot.into()), vendor_id: Some(1), device_id: Some(2), model: None }
    }

    /// 两个设备故意使用相同的厂商和设备号，未公开插槽时必须放弃关联。
    #[test]
    fn associates_exact_slots_and_keeps_software_devices() {
        let api = ApiVersion { variant: 0, major: 1, minor: 2, patch: 0 };
        let devices = [Some("0000:02:00.0"), None].map(|slot| VulkanDevice {
            name: "device".into(),
            kind: if slot.is_some() { "discrete" } else { "cpu" },
            raw_driver_version: 9,
            api_version: api,
            pci_slot: slot.map(str::to_owned),
            driver: Detection::Detected(UserDriver { name: Some("icd".into()), info: None, id: 0 }),
        });
        let gpus = Detection::Detected(vec![gpu("0000:01:00.0"), gpu("0000:02:00.0")]);
        let vk = VulkanInfo { loader_version: Some(api), devices: Detection::Detected(devices.into()) };
        let Detection::Detected(bindings) = DriverReport::from_sources(&gpus, &vk).userspace else { panic!("应有驱动数据") };
        let [physical, software] = bindings.as_slice() else { panic!("应保留物理及软件设备") };
        assert_eq!(physical.kernel_index, Some(1));
        assert!(software.kernel_index.is_none());
        assert!(matches!(&software.device.driver, Detection::Detected(d) if d.name.as_deref() == Some("icd")));
    }

    /// 一个来源不可见时保留另一个来源自己的错误及其描述。
    #[test]
    fn propagates_independent_source_states() {
        let gpus = Detection::Unknown("sysfs 不可见".into());
        let vk = VulkanInfo { loader_version: None, devices: Detection::Error("实例失败".into()) };
        let report = DriverReport::from_sources(&gpus, &vk);
        assert!(matches!(report.kernel, Detection::Unknown(_)));
        assert!(matches!(report.userspace, Detection::Error(e) if e == "实例失败"));
    }
}
