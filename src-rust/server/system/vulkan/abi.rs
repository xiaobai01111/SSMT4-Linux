//! 异位数状态只接受该 ABI 的进程实际枚举到的证据，不复用本进程的设备或 ICD 清单。

#[cfg(bundled_vulkan_probe)]
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    os::fd::AsRawFd,
    process::Command,
    time::Duration,
};

/// 确认交叉编译产物是所需的异位数 ELF；仅成功执行还不能证明其 ABI 正确。
#[cfg(any(bundled_vulkan_probe, test))]
fn matches_elf(bytes: &[u8], (class, machine): (u8, u16)) -> bool {
    // 只接受小端 ELF；ET_EXEC 和 PIE (ET_DYN) 最终都要通过实际 exec 和枚举检查。
    let Some(header) = bytes.get(..20) else {
        return false;
    };
    header[..7] == [0x7f, b'E', b'L', b'F', class, 1, 1]
        && matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
        && u16::from_le_bytes([header[18], header[19]]) == machine
}

/// 使用匿名临时文件而非管道；驱动日志再多也不阻塞子进程回收，读取量有固定上限。
#[cfg(bundled_vulkan_probe)]
fn completed_output(command: &mut Command) -> io::Result<String> {
    const LIMIT: u64 = 64 * 1024;
    let mut output = tempfile::tempfile()?;
    crate::stop_with_parent(command);
    // 缺少该位数的 ELF 解释器时，spawn 就会失败，不能按「没有设备」处理。
    let stdout = output.try_clone()?.into();
    let status = super::super::dependencies::run_command(command, stdout, Duration::from_secs(2))?;
    let size = output.metadata()?.len();
    if !status.success() || size > LIMIT {
        return Ok(String::new());
    }
    output.rewind()?;
    let mut text = String::with_capacity(size as usize);
    output.take(size).read_to_string(&mut text)?;
    Ok(text)
}

#[cfg(bundled_vulkan_probe)]
fn bundled(abi: (u8, u16)) -> io::Result<&'static str> {
    use rustix::fs::{MemfdFlags, memfd_create};

    // 只运行编译进当前发行包的字节。安装目录不需要再分发、查找或编译助手。
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/vulkan-compat-probe"));
    if !matches_elf(bytes, abi) {
        return Ok("unknown");
    }
    // 旧内核没有 MFD_EXEC 标志；只有不识别标志才重试，不绕过禁止执行的系统策略。
    let create = |flags| memfd_create("ssmt4-vulkan-probe", flags);
    let fd = match create(MemfdFlags::CLOEXEC | MemfdFlags::EXEC) {
        Err(rustix::io::Errno::INVAL) => create(MemfdFlags::CLOEXEC),
        other => other,
    }?;
    let mut file = File::from(fd);
    file.write_all(bytes)?;
    let mut command = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
    Ok(probe_state(&completed_output(&mut command)?))
}

/// 构造函数提前以 0 退出、动态加载器失败、被信号终止等均没有提供枚举结果。
#[cfg(any(bundled_vulkan_probe, test))]
fn probe_state(record: &str) -> &'static str {
    match record.lines().last() {
        Some("ssmt4:vulkan:device") => "available",
        Some("ssmt4:vulkan:unavailable") => "unavailable",
        _ => "unknown",
    }
}

#[cfg(bundled_vulkan_probe)]
pub(in super::super) fn compatibility() -> &'static str {
    // 构建脚本只为 x86 multilib 生成助手。探针仅调用 Vulkan ABI，不查找发行版程序。
    let abi = if usize::BITS == 64 { (1, 3) } else { (2, 62) };
    bundled(abi).unwrap_or("unknown")
}

#[cfg(not(bundled_vulkan_probe))]
pub(in super::super) fn compatibility() -> &'static str {
    // 无匹配探针的构建无法验证另一位数，不能用本机 Loader 或 ICD 文件补出结论。
    "unknown"
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 架构不匹配的合法程序与包装脚本都不能作为异位数证据。
    #[test]
    fn verifies_elf_class_and_machine() {
        let mut header = [0; 20];
        header[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        header[16] = 3;
        header[18] = 3;
        assert!(matches_elf(&header, (1, 3)));
        assert!(!matches_elf(&header, (2, 3)));
        assert!(!matches_elf(&header, (1, 62)));
        assert!(!matches_elf(b"#!/bin/sh", (1, 3)));
    }

    /// 特别覆盖普通成功码：未履行探针协议的成功退出不代表存在物理设备。
    #[test]
    fn requires_completed_device_evidence() {
        assert_eq!(probe_state("ssmt4:vulkan:device\n"), "available");
        assert_eq!(probe_state("ssmt4:vulkan:unavailable\n"), "unavailable");
        assert_eq!(probe_state("VK_ERROR_INITIALIZATION_FAILED"), "unknown");
        assert_eq!(probe_state(""), "unknown");
        assert_eq!(probe_state("ssmt4:vulkan:"), "unknown");
    }
}
