//! 附件只能写到本次私有暂存树；名字和实际解码长度都不能突破边界。

use super::{artifacts, invalid};
use crate::server::{download::hash_span, game_install::manifest::validate_path};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    path::Path,
};
use zip::{ZipArchive, read::ZipFile};

pub(in crate::server::migoto) const UNPACKED_LIMIT: u64 = 256 * 1024 * 1024;
pub(in crate::server::migoto) const ENTRY_LIMIT: usize = 4096;
pub(in crate::server::migoto) const PATH_DEPTH: usize = 16;

fn member_path<'a, R: Read>(entry: &'a ZipFile<'_, R>, directory: bool) -> io::Result<&'a str> {
    let name = entry.name();
    let name = if directory { name.strip_suffix('/').unwrap_or(name) } else { name };
    let file_type = entry.unix_mode().unwrap_or(0) & libc::S_IFMT;
    let expected = if directory { libc::S_IFDIR } else { libc::S_IFREG };
    // 不继承权限或特殊文件类型；Windows ZIP 可能没有 Unix 类型位。
    if file_type != 0 && file_type != expected {
        return Err(invalid(format!("3DMigoto ZIP 条目类型或路径无效：{name:?}。")));
    }
    // 同时限制隐式祖先目录的数量，不能借长路径绕过条目预算。
    if name.len() > 1024 || name.split('/').take(PATH_DEPTH + 1).count() > PATH_DEPTH {
        return Err(invalid(format!("3DMigoto ZIP 路径过长：{name:?}。")));
    }
    // 与游戏正文采用相同的 Linux / Windows 路径约束，不做名称规范化。
    validate_path(name)?;
    Ok(name)
}

pub(super) fn extract(reader: impl Read + Seek, root: &Path) -> io::Result<()> {
    let mut zip = ZipArchive::new(reader).map_err(io::Error::other)?;
    // 先按中央目录的条目数拒绝超限归档，不开始写正文。
    if zip.len() > ENTRY_LIMIT {
        return Err(invalid("3DMigoto ZIP 条目超过限制。"));
    }
    let mut remaining = UNPACKED_LIMIT;
    let mut has_file = false;
    // 目标为全新私有树；只有本次操作建立的普通文件和目录可被重访。
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(io::Error::other)?;
        let directory = entry.is_dir();
        let path = root.join(member_path(&entry, directory)?);
        let size = entry.size();
        if directory {
            extract_directory(&path, size)?;
            continue;
        }
        // 先扣除声明长度，实际读取时再验证条目没有超出声明。
        remaining = remaining.checked_sub(size).ok_or_else(|| invalid("3DMigoto ZIP 解包超过 256 MiB。"))?;
        extract_file(entry, &path, size)?;
        has_file = true;
    }
    // 只创建目录不算下载到了可部署的文件。
    if !has_file {
        return Err(invalid("3DMigoto ZIP 没有文件。"));
    }
    Ok(())
}

// 两种直接附件都只提取固定的单个 DLL，绝不使用 ZIP 中的名字构造目标路径。
pub(super) fn extract_library(reader: impl Read + Seek, root: &Path, (name, expected): (&str, &[u8; 32])) -> io::Result<()> {
    let archive_error = |error| invalid(format!("{name} 的官方 ZIP 无效：{error}"));
    let mut zip = ZipArchive::new(reader).map_err(archive_error)?;
    // 归档成员名按登记值精确匹配，保留原始分隔符。输出路径仍只使用单个已验证的库名。
    let key = if name == artifacts::compiler_library()? {
        artifacts::compiler_member()?
    } else if name == artifacts::installer_library()? {
        name
    } else {
        return Err(invalid("未知的运行库。"));
    };
    let entry = zip.by_name(key).map_err(archive_error)?;
    let kind = entry.unix_mode().unwrap_or(0) & libc::S_IFMT;
    let size = entry.size();
    if (kind != 0 && kind != libc::S_IFREG) || !(1..=UNPACKED_LIMIT).contains(&size) {
        return Err(invalid(format!("{name} 条目类型或解包大小无效。")));
    }
    let mut file = File::options().read(true).write(true).create_new(true).open(root.join(name))?;
    if io::copy(&mut entry.take(size + 1), &mut file)? != size {
        return Err(invalid(format!("{name} 解包长度不符。")));
    }
    verify_library(&file, name, expected)?;
    file.sync_all()
}

// 已发布的正文可能被替换；依然沿用解包时的上限并读取打开的普通文件。
pub(in crate::server::migoto) fn verify_library(file: &File, name: &str, expected: &[u8; 32]) -> io::Result<()> {
    let size = file.metadata()?.len();
    if !(1..=UNPACKED_LIMIT).contains(&size) || hash_span(file, 0..size, &|| false)? != *expected || file.metadata()?.len() != size {
        return Err(invalid(format!("{name} SHA-256 不匹配。")));
    }
    Ok(())
}

fn extract_directory(path: &Path, size: u64) -> io::Result<()> {
    // 目录声明可以重复，但不能带不计入解包预算的正文。
    if size != 0 {
        return Err(invalid("3DMigoto ZIP 目录包含正文。"));
    }
    fs::create_dir_all(path)
}

fn extract_file(entry: impl Read, path: &Path, size: u64) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| invalid("3DMigoto ZIP 条目缺少父目录。"))?;
    fs::create_dir_all(parent)?;
    // 禁止覆盖先前条目。按声明长度外再读一个字节，同时让 ZIP 校验 CRC。
    let mut file = File::create_new(path)?;
    if io::copy(&mut entry.take(size + 1), &mut file)? != size {
        return Err(invalid("3DMigoto ZIP 条目解包长度不符。"));
    }
    file.sync_all()
}

// 同步嵌套目录；文件正文已分别同步，随后才能将整棵树提交为新版本。
pub(super) fn sync_directories(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_directories(&entry.path())?;
        }
    }
    let directory = File::open(root)?;
    directory.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn zip_cannot_escape_or_install_links() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let files = dir.path().join("files");
        fs::create_dir(&files)?;
        // 使用原始条目名交给写入器，而非测试框架清理过的路径。
        for name in ["../escaped", "sub\\file", "C:/escaped"] {
            let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
            writer.start_file(name, SimpleFileOptions::default())?;
            writer.write_all(b"data")?;
            assert!(extract(writer.finish()?, &files).is_err(), "{name}");
        }
        // 即使链接名本身安全，也不能安装会指向暂存树之外的链接。
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.add_symlink("link", "../escaped", SimpleFileOptions::default())?;
        assert!(extract(writer.finish()?, &files).is_err());
        assert!(!dir.path().join("escaped").exists());
        assert!(fs::read_dir(files)?.next().is_none());
        Ok(())
    }
}
