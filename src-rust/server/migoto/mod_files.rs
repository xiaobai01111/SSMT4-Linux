//! 识别 3DMigoto INI 与包边界；不能从散装 INI 推断模型和纹理的归属。

use super::invalid;
use crate::server::{filesystem::descriptor, task_cache};
use rustix::fs::{AtFlags, FileType, statat};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

// shortcut: 扫描前 256 KiB 的 INI 节头；遇到有效节都位于文件尾的包时再延伸窗口。
const INI_LIMIT: u64 = 256 * 1024;
// 只匹配 3DMigoto 使用的节名称；普通软件的 settings.ini 不构成 Mod。
const SECTIONS: &[&str] =
    &["textureoverride", "shaderoverride", "shaderregex", "customshader", "commandlist", "constants", "resource", "key", "present"];

pub(super) fn excluded(name: &str) -> bool {
    // 不把导入器主配置、文件管理器配置或上游排除项识别为独立包。
    name.starts_with('.')
        || name.to_ascii_lowercase().ends_with(".disable")
        || starts_with(name, "disabled")
        || ["d3dx.ini", "desktop.ini"].iter().any(|ini| name.eq_ignore_ascii_case(ini))
}

fn starts_with(name: &str, prefix: &str) -> bool {
    let part = name.get(..prefix.len());
    part.is_some_and(|part| part.eq_ignore_ascii_case(prefix))
}

fn has_mod_section(text: &str) -> bool {
    text.lines().any(|line| {
        let Some(section) =
            line.trim_start_matches('\u{feff}').trim().strip_prefix('[').and_then(|line| line.split_once(']').map(|(section, _)| section))
        else {
            return false;
        };
        SECTIONS.iter().any(|prefix| starts_with(section.trim(), prefix))
    })
}

pub(super) fn is_mod_ini(root: &File, name: &OsStr) -> io::Result<bool> {
    let Some(text) = name.to_str() else {
        return Ok(false);
    };
    if excluded(text) || !Path::new(text).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ini")) {
        return Ok(false);
    }
    // 先固定普通文件，拒绝会重定向到其他树的链接或设备。
    let Some(file) = task_cache::open_record(root, name)? else {
        return Ok(false);
    };
    let mut bytes = Vec::new();
    file.take(INI_LIMIT).read_to_end(&mut bytes)?;
    // 支持常见 UTF-8 BOM 与 UTF-16 LE；其他编码仍按 ASCII 节名识别。
    if let Some(utf16) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let (pairs, _) = utf16.as_chunks::<2>();
        let units = pairs.iter().copied().map(u16::from_le_bytes);
        let decoded: String = char::decode_utf16(units).map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER)).collect();
        return Ok(has_mod_section(&decoded));
    }
    Ok(has_mod_section(&String::from_utf8_lossy(&bytes)))
}

pub(super) fn entry_type(root: &File, name: &OsStr) -> io::Result<FileType> {
    let stat = statat(root, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(FileType::from_raw_mode(stat.st_mode))
}

pub(super) fn contains_mod(root: &File) -> io::Result<bool> {
    // 逐层打开目录而不是缓存所有叶子的文件句柄，宽目录不需要同时持有大量描述符。
    for entry in fs::read_dir(descriptor(root))? {
        let name = entry?.file_name();
        if name.to_str().is_none_or(excluded) {
            continue;
        }
        if inspect_child(root, &name)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn inspect_child(root: &File, name: &OsStr) -> io::Result<bool> {
    // 每一层都应用加载器排除项；不能穿过禁用父目录来确认一个包。
    match entry_type(root, name)? {
        FileType::Directory => contains_mod(&task_cache::local_child(root, name)?),
        FileType::RegularFile => is_mod_ini(root, name),
        _ => Ok(false),
    }
}

pub(super) fn copy_package(source: &File, target: &File) -> io::Result<()> {
    // 导入只复制普通文件。每一层用 FD 定位，源内链接和挂载不能带入其他目录的数据。
    for entry in fs::read_dir(descriptor(source))? {
        let name = entry?.file_name();
        match entry_type(source, &name)? {
            FileType::Directory => copy_package(&task_cache::local_child(source, &name)?, &task_cache::child(target, &name)?)?,
            FileType::RegularFile => copy_file(source, target, &name)?,
            _ => return Err(invalid("Mod 文件夹含有链接或特殊文件。")),
        }
    }
    Ok(())
}

fn copy_file(source: &File, target: &File, name: &OsStr) -> io::Result<()> {
    // 普通文件必须由本次导入独占创建，复制失败不替换已有文件。
    let mut input = task_cache::open_record(source, name)?.ok_or_else(|| invalid("导入源已变化。"))?;
    let mut output = File::create_new(descriptor(target).join(name))?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()
}
