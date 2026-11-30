//! libarchive 不向调用者暴露 RAR 的所有重定向类型。检查原始头，不能把 junction、文件副本当空文件。

use super::invalid;
use crate::server::game_install::manifest::validate_path;
use std::io;

// 读取一个变长整数并推进剩余字段，不让畸形整数移位超过 64 位。
pub(super) fn vint(bytes: &mut &[u8]) -> io::Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first().ok_or_else(|| invalid("RAR5 卷头截断"))?;
        *bytes = rest;
        if shift == 63 && byte > 1 {
            break;
        }
        value |= ((byte & 127) as u64) << shift;
        if byte < 128 {
            return Ok(value);
        }
    }
    Err(invalid("RAR5 卷头整数溢出"))
}

fn take<'a>(bytes: &mut &'a [u8], size: u64) -> io::Result<&'a [u8]> {
    let (field, rest) = bytes.split_at_checked(usize::try_from(size).map_err(invalid)?).ok_or_else(|| invalid("RAR5 元数据字段越界"))?;
    *bytes = rest;
    Ok(field)
}

fn object_type(host: u64, attributes: u64) -> io::Result<()> {
    // 普通 Windows 属性中不要接受重解析点。Unix 权限可以没有文件类型高位。
    match host {
        0 if attributes & 0x400 == 0 => Ok(()),
        1 if matches!(attributes & 0o170000, 0 | 0o040000 | 0o100000) => Ok(()),
        _ => Err(invalid("RAR5 条目不是可部署的普通文件或目录")),
    }
}

pub(super) fn file_fields(kind: u64, mut fields: &[u8]) -> io::Result<()> {
    let flags = vint(&mut fields)?;
    // 这里只判定文件语义；正文长度和布局在实际解码时再限制。
    vint(&mut fields)?;
    let attributes = vint(&mut fields)?;
    // 时间戳和 CRC 均为独立的定长 uint32，可按有效位数量跳过。
    let optional_bytes = (flags & 6).count_ones() * 4;
    take(&mut fields, u64::from(optional_bytes))?;
    vint(&mut fields)?;
    let host = vint(&mut fields)?;
    let size = vint(&mut fields)?;
    let name = std::str::from_utf8(take(&mut fields, size)?).map_err(invalid)?;
    if kind == 3 {
        return service(name);
    }
    object_type(host, attributes)?;
    validate_path(name)
}

fn service(name: &str) -> io::Result<()> {
    // 快速打开、恢复记录和注释是容器本身的元数据。拒绝数据流等带正文语义的扩展。
    if matches!(name, "QO" | "RR" | "CMT") {
        return Ok(());
    }
    Err(invalid(format!("不支持 RAR5 服务记录：{name:?}")))
}

pub(super) fn extensions(mut extra: &[u8]) -> io::Result<()> {
    while !extra.is_empty() {
        let size = vint(&mut extra)?;
        let mut record = take(&mut extra, size)?;
        // 文件和服务记录共享此编号空间；1 加密，5 所有文件系统重定向。
        match vint(&mut record)? {
            1 => return Err(invalid("不支持加密 RAR5 成员")),
            5 => return Err(invalid("RAR5 成员不能重定向至另一对象")),
            _ => (),
        }
    }
    Ok(())
}
