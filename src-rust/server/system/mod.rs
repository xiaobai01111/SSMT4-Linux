//! App 按需调用系统检测。缺失的证据和探测过程中的错误分别返回给调用者。

mod autostart;
pub use autostart::ui_autostart;
mod host;
pub use host::ui_host_info;
mod minidump;
pub use minidump::ui_minidump;
mod dependencies;
pub(crate) use dependencies::getent_path;
pub(super) use dependencies::run_command;
pub use dependencies::{system_electron, ui_system_dependencies};
mod display_session;
mod distribution;
mod driver;
mod gpu;
mod report;
mod steamos;
mod vulkan;
mod window;
pub use report::ui_system_info;

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Unavailable 表示已确认资源不可用，Unknown 表示现有证据不足以作判断。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Detection<T> {
    Detected(T),
    Unavailable(String),
    Unknown(String),
    Error(String),
}

impl<T> Detection<T> {
    /// 序列化可选属性时借用快照；未检测到的值不会产生虚构默认值。
    fn value(&self) -> Option<&T> {
        match self {
            Self::Detected(value) => Some(value),
            _ => None,
        }
    }
}

/// 发行版字段逐项取自 os-release。滚动发行版可能没有版本号。
#[derive(Debug, PartialEq, Eq, Default)]
pub(crate) struct Distribution {
    pub(crate) id: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) version_id: Option<String>,
    pub(crate) pretty_name: Option<String>,
}

/// sysfs 设备路径可区分两张相同型号的显卡，数值 ID 和型号均来自可核验的数据。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Gpu {
    pub(crate) sysfs: PathBuf,
    pub(crate) pci_slot: Option<String>,
    pub(crate) vendor_id: Option<u16>,
    pub(crate) device_id: Option<u16>,
    pub(crate) model: Option<String>,
}

/// 完整保留 Vulkan 版本的变体、主次版本和修订号，便于比较多台物理设备。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ApiVersion {
    pub(crate) variant: u32,
    pub(crate) major: u32,
    pub(crate) minor: u32,
    pub(crate) patch: u32,
}

/// 设备版本来自物理设备自身的属性，Loader 的上限单独保存在报告中。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct VulkanDevice {
    pub(crate) pci_slot: Option<String>,
    pub(crate) driver: Detection<UserDriver>,
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) raw_driver_version: u32,
    pub(crate) api_version: ApiVersion,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct VulkanInfo {
    pub(crate) loader_version: Option<ApiVersion>,
    pub(crate) devices: Detection<Vec<VulkanDevice>>,
}

/// 内核驱动只采用已绑定的驱动名和模块公开的版本，内建驱动可能没有版本文件。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct KernelDriver {
    pub(crate) name: String,
    pub(crate) version: Result<Option<String>, String>,
}

/// 名称、补充描述和实现 ID 均取自同一驱动的 Vulkan 属性，不从硬件厂商反推。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UserDriver {
    pub(crate) name: Option<String>,
    pub(crate) info: Option<String>,
    pub(crate) id: i32,
}

/// 每台 Vulkan 设备单独报告，只有与内核 PCI 插槽精确匹配时才关联 sysfs GPU。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UserBinding<'a> {
    pub(crate) device: &'a VulkanDevice,
    pub(crate) kernel_index: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DriverReport<'a> {
    pub(crate) kernel: Detection<Vec<(&'a Gpu, Detection<KernelDriver>)>>,
    pub(crate) userspace: Detection<Vec<UserBinding<'a>>>,
}

/// 可选系统文件的缺失是正常情况，其他错误携带路径和原始错误类别返回。
fn optional<T>(path: &Path, result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
    }
}

/// sysfs 文本常带行尾换行，空属性与未提供的属性都表示没有可用的值。
fn attribute(path: &Path) -> io::Result<Option<String>> {
    let text = optional(path, fs::read_to_string(path))?;
    Ok(text.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()))
}

/// X11 地址可与 Wayland 同时存在（如 XWayland），只记录该端点是否对当前进程可见。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DisplaySession {
    Wayland { x11_display: bool },
    X11,
    NonGraphical,
}

/// 调用方给出可信程序和逐项参数。None 只检查可执行性，Some（包括空列表）会启动程序。
#[cfg_attr(not(test), expect(dead_code, reason = "依赖检查目标由按需检测的业务调用方构造"))]
#[derive(Debug)]
pub(crate) enum Dependency<'a> {
    Program { program: &'a Path, arguments: Option<&'a [&'a str]> },
    Library(&'a Path),
}

/// 仅供进程入口分派内部装载助手，在初始化应用数据之前返回。
pub(crate) fn library_probe_exit() -> Option<std::process::ExitCode> {
    dependencies::library_probe_exit()
}

pub(crate) struct System;

#[cfg_attr(not(test), expect(dead_code, reason = "系统检测由 App 按需调用"))]
impl System {
    /// 按输入顺序返回每个目标的结果。timeout 单独约束每个外部探测进程。
    pub(crate) fn check_dependencies(targets: &[Dependency<'_>], timeout: std::time::Duration) -> Vec<Detection<()>> {
        dependencies::check(targets, timeout)
    }

    /// 使用已有发行版快照，不重复读取系统文件。
    pub(crate) fn detect_steamos(distro: &Detection<Distribution>) -> Detection<bool> {
        steamos::detect(distro)
    }

    /// 根据当前进程继承的会话变量判断，结果描述本会话。
    pub(crate) fn detect_display_session() -> Detection<DisplaySession> {
        display_session::detect()
    }

    /// 复用同一次 GPU 和 Vulkan 枚举，两个来源可以分别成功或失败。
    pub(crate) fn detect_drivers<'a>(gpus: &'a Detection<Vec<Gpu>>, vulkan: &'a VulkanInfo) -> DriverReport<'a> {
        DriverReport::from_sources(gpus, vulkan)
    }

    /// 只创建查询所需的实例，返回前释放所有 Vulkan 对象。
    pub(crate) fn detect_vulkan() -> VulkanInfo {
        vulkan::detect(Path::new("libvulkan.so.1"))
    }

    /// DX12 只用 64 位宿主进程的实际物理设备证据，不从其他 ABI 推断。
    pub(crate) fn vulkan64_status() -> &'static str {
        if usize::BITS != 64 {
            return "unknown";
        }
        report::native_status(&Self::detect_vulkan().devices)
    }

    /// 返回按物理设备路径排序的快照，枚举过程中的热插拔可能使快照不完整。
    pub(crate) fn detect_gpus() -> Detection<Vec<Gpu>> {
        gpu::detect(Path::new("/sys"), &[Path::new("/usr/share/hwdata/pci.ids"), Path::new("/usr/share/misc/pci.ids")])
    }

    pub(crate) fn detect_distribution() -> Detection<Distribution> {
        distribution::detect(Path::new("/etc/os-release"), Path::new("/usr/lib/os-release"))
    }
}

/// 临时系统文件写入失败时指出样例路径，避免误把准备失败当成检测结果。
#[cfg(test)]
fn write_fixture(path: &Path, text: &str) -> io::Result<()> {
    let written = fs::write(path, text);
    written.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 实机结果随运行环境变化；缺失系统资源也应是可描述的检测结果。
    #[test]
    fn inspect_current_linux_environment() {
        println!("display = {:?}", System::detect_display_session());
        let targets = [Dependency::Program { program: Path::new("sh"), arguments: None }];
        let checks = System::check_dependencies(&targets, std::time::Duration::from_secs(2));
        println!("dependencies (sh) = {checks:?}");
        assert_eq!(checks.len(), targets.len());
        let vulkan = System::detect_vulkan();
        println!("vulkan = {vulkan:?}");
        if let Detection::Detected(devices) = &vulkan.devices {
            assert!(!devices.is_empty());
        }
        let gpus = System::detect_gpus();
        println!("gpus = {gpus:?}");
        println!("drivers = {:?}", System::detect_drivers(&gpus, &vulkan));
        if let Detection::Detected(devices) = &gpus {
            assert!(!devices.is_empty());
        }
        let distro = System::detect_distribution();
        println!("distribution = {distro:?}");
        println!("steamos = {:?}", System::detect_steamos(&distro));
        if let Detection::Detected(distro) = distro {
            assert!(distro.id.is_some() || distro.name.is_some() || distro.pretty_name.is_some());
        }
    }
}
