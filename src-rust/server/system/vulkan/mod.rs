//! 通过 Loader 的 Vulkan ABI 查询物理设备。无窗口、显示服务器或逻辑设备也可以探测。

mod abi;
pub(super) use abi::compatibility;

use super::{ApiVersion, Detection, UserDriver, VulkanDevice, VulkanInfo};
use ash::{Entry, Instance, LoadingError, vk};
use std::path::Path;

/// 调用期间持有 Loader，析构实例后才允许底层动态库卸载。
struct LiveInstance {
    instance: Instance,
    _entry: Entry,
    api: u32,
    properties2: Option<vk::PFN_vkGetPhysicalDeviceProperties2>,
}

impl Drop for LiveInstance {
    fn drop(&mut self) {
        // SAFETY: 没有创建子设备或异步工作，句柄由本对象独占，分配器与创建时相同。
        unsafe { self.instance.destroy_instance(None) };
    }
}

/// ash 按 Vulkan 头文件定义的位宽解包，不对不同设备的版本取最大或最小值。
fn version(raw: u32) -> ApiVersion {
    ApiVersion {
        variant: vk::api_version_variant(raw),
        major: vk::api_version_major(raw),
        minor: vk::api_version_minor(raw),
        patch: vk::api_version_patch(raw),
    }
}

/// 1.0 Loader 通过 KHR 扩展查询扩展属性，1.1 起该入口属于核心 API。
fn properties_extension(entry: &Entry, api: u32) -> Result<Option<*const std::ffi::c_char>, vk::Result> {
    if api >= vk::API_VERSION_1_1 {
        return Ok(None);
    }
    let name = ash::khr::get_physical_device_properties2::NAME;
    // SAFETY: 只读取全局实例扩展列表，返回的名称随属性数组存活。
    let extensions = unsafe { entry.enumerate_instance_extension_properties(None) }?;
    Ok(extensions.iter().any(|p| p.extension_name_as_c_str() == Ok(name)).then_some(name.as_ptr()))
}

/// 对外报告 Loader 的实际版本，探测实例只请求驱动属性查询所需的最高版本 1.2。
fn create_instance(entry: Entry, supported: u32) -> Result<LiveInstance, vk::Result> {
    let api = supported.min(vk::API_VERSION_1_2);
    let extension = properties_extension(&entry, api)?;
    let app = vk::ApplicationInfo::default().api_version(api);
    let info = vk::InstanceCreateInfo::default().application_info(&app).enabled_extension_names(extension.as_slice());
    // SAFETY: 创建信息及其中引用的 app 均存活至调用结束，实例交给 LiveInstance 唯一管理。
    let instance = unsafe { entry.create_instance(&info, None) }?;
    // 旧 Loader 只有启用 KHR 扩展才可调用该入口；新 Loader 使用实例核心入口。
    let properties2 = match extension {
        Some(_) => {
            Some(ash::khr::get_physical_device_properties2::Instance::new(&entry, &instance).fp().get_physical_device_properties2_khr)
        }
        None if api >= vk::API_VERSION_1_1 => Some(instance.fp_v1_1().get_physical_device_properties2),
        None => None,
    };
    Ok(LiveInstance { instance, _entry: entry, api, properties2 })
}

type Identity = (Option<String>, Detection<UserDriver>);

/// 两个文本属性独立可选；即使缺少名字，也可能有足以识别提供方的注册驱动 ID。
fn driver_info(p: &vk::PhysicalDeviceDriverProperties<'_>) -> Detection<UserDriver> {
    let text = |value: &std::ffi::CStr| value.to_str().ok().filter(|s| !s.is_empty()).map(str::to_owned);
    let name = p.driver_name_as_c_str().ok().and_then(text);
    let info = p.driver_info_as_c_str().ok().and_then(text);
    let id = p.driver_id.as_raw();
    if name.is_none() && info.is_none() && id == 0 {
        return Detection::Unknown("Vulkan 驱动未公开身份".into());
    }
    Detection::Detected(UserDriver { name, info, id })
}

/// 实例和设备都达到 1.2 才能直接使用核心驱动属性，低版本需要设备报告 KHR 扩展。
fn property_support(live: &LiveInstance, device: vk::PhysicalDevice, api: u32) -> Result<(bool, bool), String> {
    // SAFETY: device 来自 live 的枚举，查询结果由 Rust 拥有。
    let extensions = unsafe { live.instance.enumerate_device_extension_properties(device) }.map_err(|e| e.to_string())?;
    let has = |name| extensions.iter().any(|p| p.extension_name_as_c_str() == Ok(name));
    let pci = has(ash::ext::pci_bus_info::NAME);
    let driver = api >= vk::API_VERSION_1_2 || has(ash::khr::driver_properties::NAME);
    Ok((pci, driver))
}

/// 仅将可用的属性结构链接到 pNext。独立检查插槽和驱动扩展，未报告插槽的设备仍可识别驱动。
fn identity(live: &LiveInstance, device: vk::PhysicalDevice, props: &vk::PhysicalDeviceProperties) -> Result<Identity, String> {
    let unknown = Detection::Unknown("设备未公开 Vulkan 驱动属性".into());
    let Some(get_properties) = live.properties2 else {
        // Vulkan 1.0 实例缺少扩展查询入口时，基础查询仍可提供设备名称和 API 版本。
        return Ok((None, unknown));
    };
    let (pci, driver) = property_support(live, device, live.api.min(props.api_version))?;
    let mut bus = vk::PhysicalDevicePCIBusInfoPropertiesEXT::default();
    let mut user = vk::PhysicalDeviceDriverProperties::default();
    // 零初始化结构已由 ash 填写 sType，未请求的结构保持在链外。
    let mut values = vk::PhysicalDeviceProperties2::default();
    if pci {
        values = values.push_next(&mut bus);
    }
    if driver {
        values = values.push_next(&mut user);
    }
    // SAFETY: 属性链上的输出缓冲区保持有效，query 是该实例启用的核心或 KHR 入口。
    unsafe { get_properties(device, &mut values) };
    // BDF 使用与 PCI_SLOT_NAME 相同的十六进制格式，保留 domain 和 function。
    let slot = pci.then(|| format!("{:04x}:{:02x}:{:02x}.{:x}", bus.pci_domain, bus.pci_bus, bus.pci_device, bus.pci_function));
    let user = if driver { driver_info(&user) } else { unknown };
    Ok((slot, user))
}

/// Vulkan 类型来自 ICD；未来枚举值与规范中已定义的 OTHER 不混为一类。
fn device_kind(kind: vk::PhysicalDeviceType) -> &'static str {
    match kind {
        vk::PhysicalDeviceType::INTEGRATED_GPU => "integrated",
        vk::PhysicalDeviceType::DISCRETE_GPU => "discrete",
        vk::PhysicalDeviceType::VIRTUAL_GPU => "virtual",
        vk::PhysicalDeviceType::CPU => "cpu",
        vk::PhysicalDeviceType::OTHER => "other",
        _ => "unknown",
    }
}

/// 损坏的名称不能让同一枚举中的其他设备、甚至本设备的 API 信息消失。
fn device_info(p: &vk::PhysicalDeviceProperties, (pci_slot, driver): Identity) -> VulkanDevice {
    let name = p
        .device_name_as_c_str()
        .ok()
        .and_then(|s| s.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{:04x}:{:04x}", p.vendor_id, p.device_id));
    VulkanDevice {
        pci_slot,
        driver,
        name,
        api_version: version(p.api_version),
        kind: device_kind(p.device_type),
        raw_driver_version: p.driver_version,
    }
}

fn enumerate(live: &LiveInstance) -> Result<Vec<VulkanDevice>, vk::Result> {
    // SAFETY: 物理设备句柄由这个实例枚举，所有属性查询均在销毁实例之前完成。
    let devices = unsafe { live.instance.enumerate_physical_devices() }?;
    Ok(devices
        .into_iter()
        .map(|device| {
            // SAFETY: 句柄属于当前枚举的实例。
            let props = unsafe { live.instance.get_physical_device_properties(device) };
            // 扩展属性即使失败，基础属性仍能独立构成设备记录。
            let identity =
                identity(live, device, &props).unwrap_or_else(|e| (None, Detection::Error(format!("查询 Vulkan 驱动属性失败: {e}"))));
            device_info(&props, identity)
        })
        .collect())
}

/// 分别记录实例和设备阶段。明确的不兼容或初始化失败表示本次环境不可用，
/// 而内存不足、设备丢失等错误不能证明有没有可用驱动。
fn failure(stage: &str, error: vk::Result) -> Detection<Vec<VulkanDevice>> {
    let reason = format!("{stage}: {error}");
    match error {
        vk::Result::ERROR_INCOMPATIBLE_DRIVER | vk::Result::ERROR_INITIALIZATION_FAILED => Detection::Unavailable(reason),
        _ => Detection::Error(reason),
    }
}

/// 零设备与枚举出错分别返回。实例创建失败时不会执行后续的设备查询。
fn inspect<I>(
    created: Result<I, vk::Result>,
    enumerate: impl FnOnce(&I) -> Result<Vec<VulkanDevice>, vk::Result>,
) -> Detection<Vec<VulkanDevice>> {
    let instance = match created {
        Ok(live) => live,
        Err(e) => return failure("创建 Vulkan 实例失败", e),
    };
    match enumerate(&instance) {
        Ok(devices) if devices.is_empty() => Detection::Unavailable("Vulkan 实例已创建，未枚举到物理设备".into()),
        Ok(devices) => Detection::Detected(devices),
        Err(e) => failure("枚举 Vulkan 物理设备失败", e),
    }
}

/// Loader 版本与物理设备结果互不替代：没有可用 ICD 时，仍可能查到 Loader 版本。
pub(super) fn detect(library: &Path) -> VulkanInfo {
    // SAFETY: 生产调用使用固定的系统 Vulkan soname 和 ash 生成的 ABI 绑定。
    let loaded = unsafe { Entry::load_from(library) };
    let mut loader_version = None;
    let devices = match loaded {
        Ok(entry) => {
            // SAFETY: 查询使用同一 Entry；旧 Loader 没有版本函数时规范规定为 1.0。
            match unsafe { entry.try_enumerate_instance_version() } {
                Ok(raw) => {
                    let supported = raw.unwrap_or(vk::API_VERSION_1_0);
                    loader_version = Some(version(supported));
                    inspect(create_instance(entry, supported), enumerate)
                }
                Err(e) => failure("查询 Vulkan Loader 版本失败", e),
            }
        }
        Err(LoadingError::LibraryLoadFailure(e)) => Detection::Unavailable(format!("无法加载 {}: {e}", library.display())),
        Err(e) => Detection::Error(format!("Vulkan Loader 入口无效: {e}")),
    };
    VulkanInfo { loader_version, devices }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 使用绝对路径测试真实的动态加载失败，即使宿主机安装了 Vulkan 也能覆盖该分支。
    #[test]
    fn missing_loader_is_unavailable() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let missing = tmp.path().join("missing-loader.so");
        assert!(matches!(detect(&missing).devices, Detection::Unavailable(e) if e.contains("missing-loader.so")));
    }

    /// 设备与驱动厂商不必相同，名称、描述和实现 ID 各自保留。
    #[test]
    fn reads_reported_driver_identity() {
        let empty = vk::PhysicalDeviceDriverProperties::default();
        assert!(matches!(driver_info(&empty), Detection::Unknown(_)));
        let props =
            empty.driver_id(vk::DriverId::MESA_RADV).driver_name(c"example").expect("短名称").driver_info(c"release 7").expect("短描述");
        let result = driver_info(&props);
        assert!(
            matches!(result, Detection::Detected(d) if d.name.as_deref() == Some("example") && d.info.as_deref() == Some("release 7") && d.id == vk::DriverId::MESA_RADV.as_raw())
        );
    }

    /// 模拟实例创建和两种枚举结果，确保失败阶段不会被下一阶段掩盖。
    #[test]
    fn distinguishes_failed_instance_failed_enumeration_and_zero_devices() {
        let failed = inspect::<()>(Err(vk::Result::ERROR_INITIALIZATION_FAILED), |_| panic!("不可枚举"));
        assert!(matches!(failed, Detection::Unavailable(e) if e.contains("实例")));
        let live = ();
        assert!(matches!(inspect(Ok(live), |_| Ok(vec![])), Detection::Unavailable(e) if e.contains("实例已创建")));
        assert!(matches!(inspect(Ok(live), |_| Err(vk::Result::ERROR_DEVICE_LOST)), Detection::Error(_)));
    }

    /// 同一个实例下新旧设备各自使用自己的 API 版本，类型不能从名称或厂商推测。
    #[test]
    fn preserves_each_physical_devices_own_api_version() {
        let samples = [
            (vk::PhysicalDeviceType::INTEGRATED_GPU, "integrated"),
            (vk::PhysicalDeviceType::DISCRETE_GPU, "discrete"),
            (vk::PhysicalDeviceType::VIRTUAL_GPU, "virtual"),
            (vk::PhysicalDeviceType::CPU, "cpu"),
            (vk::PhysicalDeviceType::OTHER, "other"),
            (vk::PhysicalDeviceType::from_raw(99), "unknown"),
        ];
        for (index, (device_type, expected)) in samples.into_iter().enumerate() {
            let api_version = vk::make_api_version(0, 1, 2, index as u32);
            let props = vk::PhysicalDeviceProperties { device_type, api_version, ..Default::default() };
            let actual = device_info(&props, (None, Detection::Unknown("没有扩展".into())));
            assert_eq!(actual.api_version, version(api_version));
            assert_eq!(actual.kind, expected);
        }
    }
}
