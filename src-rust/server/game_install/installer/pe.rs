//! 只接受具有实际入口节的用户态 Windows PE；MZ、自解压文件名或扩展名本身不是执行授权。

use std::{fs::File, io, os::unix::fs::FileExt};

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "声明的安装器不是普通 Windows PE 可执行程序")
}
fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}
fn dword(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("固定宽度 PE 字段"))
}

fn header(file: &File) -> io::Result<(u64, [u8; 24])> {
    // DOS 头只用于取得 PE 签名偏移；定长读避免恶意偏移触发按文件长度分配。
    let mut dos = [0; 64];
    file.read_exact_at(&mut dos, 0)?;
    let offset = u64::from(dword(&dos, 60));
    if &dos[..2] != b"MZ" || offset < 64 {
        return Err(invalid());
    }
    let mut coff = [0; 24];
    file.read_exact_at(&mut coff, offset)?;
    // IMAGE_FILE_EXECUTABLE_IMAGE 必须存在，DLL 和系统驱动即使有入口点也不运行。
    if &coff[..4] != b"PE\0\0" || word(&coff, 22) & 0x3002 != 2 {
        return Err(invalid());
    }
    Ok((offset + 24, coff))
}

fn layout(machine: u16, magic: u16) -> Option<u16> {
    // PE32 与 PE32+ 的固定头长度不同；不将 ROM 映像或架构不符的头误作安装器。
    match (machine, magic) {
        (0x14c | 0x1c4, 0x10b) => Some(96),
        (0x8664 | 0xaa64, 0x20b) => Some(112),
        _ => None,
    }
}

fn executable_section(section: &[u8], entry: u32, size: u64) -> bool {
    let base = dword(section, 12);
    let length = dword(section, 16);
    let end = u64::from(dword(section, 20)) + u64::from(length);
    // 入口 RVA 必须落在文件中有实际字节的可执行节内，而不是只在内存中补零的区域。
    dword(section, 36) & 0x2000_0000 != 0 && end <= size && entry.checked_sub(base).is_some_and(|r| r < length)
}

pub(super) fn check(file: &File) -> io::Result<()> {
    let (at, coff) = header(file)?;
    let mut optional = [0; 72];
    file.read_exact_at(&mut optional, at)?;
    let minimum = layout(word(&coff, 4), word(&optional, 0)).ok_or_else(invalid)?;
    let n = word(&coff, 6);
    let length = word(&coff, 20);
    // Windows 最多接受 96 个节，只允许正常图形/控制台程序子系统。
    if !(1..=96).contains(&n) || length < minimum || !matches!(word(&optional, 68), 2 | 3) {
        return Err(invalid());
    }
    let start = at + u64::from(length);
    let size = file.metadata()?.len();
    // 用 COFF 声明的可选头长度定位节表，并在逐节解析前验证完整范围。
    if start + u64::from(n) * 40 > size {
        return Err(invalid());
    }
    for index in 0..n {
        let mut section = [0; 40];
        file.read_exact_at(&mut section, start + u64::from(index) * 40)?;
        if executable_section(&section, dword(&optional, 16), size) {
            return Ok(());
        }
    }
    Err(invalid())
}
