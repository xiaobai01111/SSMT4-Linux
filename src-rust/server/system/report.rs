//! 系统信息助手只组合当前主机的检测快照，不打开配置、数据库或资源目录。

use super::{ApiVersion, Detection, DisplaySession, Distribution, DriverReport, Gpu, KernelDriver, System, VulkanDevice, vulkan};
use serde::{Serialize, Serializer};
use std::{borrow::Cow, ffi::OsString, fmt, io};

/// 两种位数分开报告，不能用单个 Loader 版本号填充任意一侧的可用性。
#[derive(Serialize)]
struct Report<'a> {
    distribution: Option<Cow<'a, str>>,
    display: Option<&'static str>,
    vulkan: Option<ApiVersion>,
    vulkan32: &'static str,
    vulkan64: &'static str,
    gpus: Vec<GpuRow<'a>>,
}

/// 未能取得的每个属性序列化为 null；
/// 保留字段以便桌面区分未知和协议不匹配。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GpuRow<'a> {
    name: Cow<'a, str>,
    // 从 sysfs 单独发现的卡没有 Vulkan 设备类型，使用 unknown 而非 other。
    kind: &'static str,
    pci: Option<&'a str>,
    // 内核绑定名独立于 ICD 名称；
    // 内建驱动可以没有模块版本文件。
    kernel_driver: Option<&'a str>,
    kernel_version: Option<&'a str>,
    driver: Option<&'a str>,
    driver_version: Option<Cow<'a, str>>,
    provider: Option<&'static str>,
    api: Option<ApiVersion>,
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 标准 Vulkan 的 variant 为零；
        // 其他变体不能伪装成相同版本的标准 Vulkan。
        if self.variant != 0 {
            write!(f, "{}:", self.variant)?;
        }
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl Serialize for ApiVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// PRETTY_NAME 一般已经含有版本；
/// 只有确实读到了独立的版本字段时才补充它。
fn distribution(d: &Distribution) -> Option<Cow<'_, str>> {
    let name = d.pretty_name.as_deref().or(d.name.as_deref()).or(d.id.as_deref())?;
    let version = d.version_id.as_deref().or(d.version.as_deref());
    match version {
        Some(v) if !name.contains(v) => Some(format!("{name} {v}").into()),
        _ => Some(name.into()),
    }
}

fn display(session: &DisplaySession) -> &'static str {
    // DISPLAY 可能只是转发的端点，Wayland 会话仍报告外层显示协议。
    match session {
        DisplaySession::Wayland { .. } => "Wayland",
        DisplaySession::X11 => "X11",
        DisplaySession::NonGraphical => "TTY",
    }
}

/// 没有产品名时使用内核的数字标识或 sysfs 节点，不从其他卡借用型号。
fn sysfs_name(gpu: &Gpu) -> Cow<'_, str> {
    if let Some(name) = &gpu.model {
        return Cow::Borrowed(name);
    }
    if let (Some(vendor), Some(device)) = (gpu.vendor_id, gpu.device_id) {
        return format!("{vendor:04x}:{device:04x}").into();
    }
    gpu.sysfs.file_name().unwrap_or(gpu.sysfs.as_os_str()).to_string_lossy()
}

impl<'a> GpuRow<'a> {
    fn from_sysfs(gpu: &'a Gpu) -> Self {
        Self {
            name: sysfs_name(gpu),
            kind: "unknown",
            pci: gpu.pci_slot.as_deref(),
            kernel_driver: None,
            kernel_version: None,
            driver: None,
            driver_version: None,
            provider: None,
            api: None,
        }
    }

    fn from_vulkan(device: &'a VulkanDevice) -> Self {
        let (provider, driver_version) = device.driver_release();
        Self {
            name: Cow::Borrowed(&device.name),
            kind: device.kind,
            pci: device.pci_slot.as_deref(),
            kernel_driver: None,
            kernel_version: None,
            driver: device.driver.value().and_then(|d| d.name.as_deref()),
            driver_version,
            provider,
            api: Some(device.api_version),
        }
    }

    fn with_kernel(mut self, kernel: &'a Detection<KernelDriver>) -> Self {
        if let Some(driver) = kernel.value() {
            self.kernel_driver = Some(&driver.name);
            self.kernel_version = driver.version.as_ref().ok().and_then(|s| s.as_deref());
        }
        self
    }
}

/// sysfs 行先占住稳定的位置；
/// 同一插槽的第二个 ICD 另起一行，不覆盖首个实现。
fn gpu_rows<'a>(report: &'a DriverReport<'a>) -> Vec<GpuRow<'a>> {
    let kernel = report.kernel.value().map(Vec::as_slice).unwrap_or_default();
    let users = report.userspace.value().map(Vec::as_slice).unwrap_or_default();
    let mut rows = Vec::with_capacity(kernel.len().max(users.len()));
    rows.extend(kernel.iter().map(|(gpu, driver)| GpuRow::from_sysfs(gpu).with_kernel(driver)));
    for binding in users {
        let row = GpuRow::from_vulkan(binding.device);
        // 索引来自同次内核枚举的精确 BDF 匹配，绝不将无插槽软件设备关联到首张卡。
        match binding.kernel_index {
            Some(i) if rows[i].api.is_none() => rows[i] = row.with_kernel(&kernel[i].1),
            Some(i) => rows.push(row.with_kernel(&kernel[i].1)),
            None => rows.push(row),
        }
    }
    rows
}

/// 版本库存在并不表示有 ICD；只有实际枚举到物理设备才算本 ABI 可用。
pub(super) fn native_status(devices: &Detection<Vec<VulkanDevice>>) -> &'static str {
    match devices {
        Detection::Detected(list) if !list.is_empty() => "available",
        Detection::Detected(_) | Detection::Unavailable(_) => "unavailable",
        Detection::Unknown(_) | Detection::Error(_) => "unknown",
    }
}

/// 输出流由 CLI 提供；所有可选探测错误都留在对应字段，唯有无效参数或输出失败才报错。
pub fn ui_system_info(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    if !args.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "ui-system-info 不接收参数"));
    }
    // 两条图形枚举各做一次，驱动报告借用这些结果；
    // 发行版与会话不依赖图形栈成功。
    let distro = System::detect_distribution();
    let session = System::detect_display_session();
    let gpus = System::detect_gpus();
    let vk = System::detect_vulkan();
    let drivers = System::detect_drivers(&gpus, &vk);
    let native = native_status(&vk.devices);
    let compat = vulkan::compatibility();
    let (vulkan32, vulkan64) = if usize::BITS == 64 { (compat, native) } else { (native, compat) };
    let snapshot = Report {
        distribution: distro.value().and_then(distribution),
        display: session.value().map(display),
        vulkan: vk.loader_version,
        vulkan32,
        vulkan64,
        gpus: gpu_rows(&drivers),
    };
    Ok(serde_json::to_writer(out, &snapshot)?)
}

#[cfg(test)]
mod tests {
    use super::super::{UserBinding, UserDriver};
    use super::*;

    /// 没有 VERSION 的滚动发行版只展示名字；
    /// 独立版本既不能遗漏，也不能重复。
    #[test]
    fn distro_label_uses_only_reported_version() {
        let mut distro = Distribution { pretty_name: Some("Example Linux".into()), ..Default::default() };
        assert_eq!(distribution(&distro).as_deref(), Some("Example Linux"));
        distro.version_id = Some("10".into());
        assert_eq!(distribution(&distro).as_deref(), Some("Example Linux 10"));
        distro.pretty_name = Some("Example Linux 10 (Stable)".into());
        assert_eq!(distribution(&distro).as_deref(), Some("Example Linux 10 (Stable)"));
    }

    /// 一个 PCI 设备没有可用 Vulkan ICD，另外有一个软件设备；报告必须保留两者。
    #[test]
    fn preserves_kernel_only_and_software_rows_without_guessing() -> serde_json::Result<()> {
        let hardware = Gpu {
            sysfs: "/sys/example".into(),
            pci_slot: Some("0000:01:00.0".into()),
            vendor_id: Some(0x10de),
            device_id: None,
            model: Some("AD107M".into()),
        };
        let kernel = KernelDriver { name: "nvidia".into(), version: Ok(Some("580.1".into())) };
        // 软件驱动报告 Mesa；即使硬件厂商是 NVIDIA，也不可把它当作提供方或型号来源。
        let device = VulkanDevice {
            name: "llvmpipe".into(),
            kind: "cpu",
            pci_slot: None,
            raw_driver_version: 7,
            api_version: ApiVersion { variant: 0, major: 1, minor: 3, patch: 9 },
            driver: Detection::Detected(UserDriver {
                name: Some("llvmpipe".into()),
                info: Some("Mesa 25.0.7".into()),
                id: ash::vk::DriverId::MESA_LLVMPIPE.as_raw(),
            }),
        };
        let report = DriverReport {
            kernel: Detection::Detected(vec![(&hardware, Detection::Detected(kernel))]),
            userspace: Detection::Detected(vec![UserBinding { device: &device, kernel_index: None }]),
        };
        let rows = serde_json::to_value(gpu_rows(&report))?;
        assert_eq!(
            rows,
            serde_json::json!([
                { "name":"AD107M", "kind":"unknown", "pci":"0000:01:00.0", "kernelDriver":"nvidia",
                  "kernelVersion":"580.1", "driver":null, "driverVersion":null, "provider":null, "api":null },
                { "name":"llvmpipe", "kind":"cpu", "pci":null, "kernelDriver":null, "kernelVersion":null,
                  "driver":"llvmpipe", "driverVersion":"Mesa 25.0.7", "provider":"Mesa", "api":"1.3.9" }
            ])
        );
        // 报告仅依赖可证实的物理枚举结果，不会因为加载成功或发生未知错误就标为可用。
        assert_eq!(native_status(&Detection::Detected(vec![device])), "available");
        assert_eq!(native_status(&Detection::Detected(vec![])), "unavailable");
        assert_eq!(native_status(&Detection::Error("枚举失败".into())), "unknown");
        Ok(())
    }
}
