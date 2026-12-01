//! 关联复用原任务的 C: 启动器；Windows 路径仅由已有 dosdevices 推导。

use super::{invalid, source, workspace};
use crate::server::{
    filesystem::descriptor,
    game_install::{deploy, layout::PREFIX, manifest, registry},
    task_cache,
};
use std::{
    cmp::Reverse,
    fs::{self, DirEntry, File},
    io,
    path::{Path, PathBuf},
};

pub(super) fn prefix(data: &Path, record: &registry::Installed) -> io::Result<File> {
    // 不从导入的目录、不从资源最新声明推导已安装的启动器。
    record.validate_entry()?;
    let entry = record.prefix_entry().ok_or_else(|| invalid("关联需要受管的 C: 启动器"))?;
    let task = workspace::task(data, record.job_id)?;
    registry::verified_receipt(&task, record)?;
    task_cache::local_child(&task, record.folder.as_ref())?;
    let prefix = task_cache::local_child(&task, PREFIX.as_ref())?;
    let drive_c = task_cache::local_child(&prefix, "drive_c".as_ref())?;
    deploy::regular(&drive_c, Path::new(entry))?;
    Ok(prefix)
}

// 相对任务路径以当前活动根为准，迁移后不使用旧 Prefix 的绝对路径。
pub(super) fn drive_path(data: &Path, job: i64) -> PathBuf {
    data.join("Game").join(job.to_string()).join(PREFIX).join("drive_c")
}

pub(super) fn body_location<'a>(
    data: &Path,
    receipt: &registry::Installed,
    (root, id): (&'a Path, &source::Identity),
) -> io::Result<Option<&'a str>> {
    let prefix = prefix(data, receipt)?;
    let drive = drive_path(data, receipt.job_id);
    // 其他树仍按外部目录检查，不因某个目录里也有 drive_c 而变成 C:。
    let Ok(relative) = root.strip_prefix(drive) else { return Ok(None) };
    let entry = receipt.prefix_entry().ok_or_else(|| invalid("关联需要受管的 C: 启动器"))?;
    // 不能把整个盘符或包含已验证启动器的父目录认作游戏正文。
    if relative.as_os_str().is_empty() || Path::new(entry).starts_with(relative) {
        return Err(invalid("请选 C: 中独立的游戏正文子目录，不要选择整个盘符或启动器目录"));
    }
    let text = relative.to_str().ok_or_else(|| invalid("游戏正文子目录无法用 UTF-8 表示"))?;
    manifest::validate_path(text)?;
    check_body(&prefix, relative, id)?;
    Ok(Some(text))
}

// 仅以当前任务的真实 drive_c 句柄确认记录的子目录身份。
pub(super) fn check_body(prefix: &File, relative: &Path, id: &source::Identity) -> io::Result<()> {
    let drive = task_cache::local_child(prefix, "drive_c".as_ref())?;
    source::check_child(&drive, relative, id)
}

pub(super) fn root_path(prefix: &File, root: &Path) -> io::Result<Option<String>> {
    // Wine 没有该盘符或缺少实际映射时返回 null，不建立 G:/Z: 或猜测 C:。
    let Some(drives) = dosdevices(prefix)? else { return Ok(None) };
    let mut best = None;
    for dir in fs::read_dir(descriptor(&drives))? {
        // 同一根的映射祖先越深，给用户的 Windows 路径就越具体。
        best = best.into_iter().chain(candidate(root, &dir?)?).max_by_key(|candidate| candidate.key);
    }
    // 只在选定盘符后构造 Windows 规范路径。
    Ok(best.map(|m| format!("{}:\\{}", char::from(m.key.1.0), m.relative.replace('/', "\\"))))
}

fn dosdevices(prefix: &File) -> io::Result<Option<File>> {
    match task_cache::local_child(prefix, "dosdevices".as_ref()) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if source::missing_or_changed(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

// 平级映射按盘符打破平局，不依赖目录枚举顺序。
struct DriveMatch<'a> {
    key: (usize, Reverse<u8>),
    relative: &'a str,
}

fn candidate<'a>(root: &'a Path, entry: &DirEntry) -> io::Result<Option<DriveMatch<'a>>> {
    let Some((letter, target)) = drive(entry)? else { return Ok(None) };
    let key = (target.as_os_str().len(), Reverse(letter));
    Ok(relative_path(root, &target).map(|relative| DriveMatch { key, relative }))
}

fn relative_path<'a>(root: &'a Path, target: &Path) -> Option<&'a str> {
    let relative = root.strip_prefix(target).ok()?.to_str()?;
    // 例如 Linux 名称中的冒号不能误作 Windows 数据流或盘符分隔符。
    (relative.is_empty() || manifest::validate_path(relative).is_ok()).then_some(relative)
}

fn drive(entry: &DirEntry) -> io::Result<Option<(u8, PathBuf)>> {
    let name = entry.file_name();
    let [letter, b':'] = name.as_encoded_bytes() else { return Ok(None) };
    // 只读盘符链接；c:: 指向卷设备，并不代表安装目录实际可见。
    if !letter.is_ascii_alphabetic() || !entry.file_type()?.is_symlink() {
        return Ok(None);
    }
    let target = entry.path().canonicalize().and_then(|path| Ok(path.metadata()?.is_dir().then_some(path)));
    match target {
        Ok(target) => Ok(target.map(|path| (letter.to_ascii_uppercase(), path))),
        Err(e) if source::missing_or_changed(&e) || e.kind() == io::ErrorKind::PermissionDenied => Ok(None),
        Err(e) => Err(e),
    }
}
