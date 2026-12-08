//! 轻量发行包和源码桌面共用系统 Electron，不探测安装包内的运行时。

use super::{check_executable, search_path};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
};

const ELECTRON: &str = "electron";

/// 普通命令及无候选情况仍交给系统启动，保留原有错误。
pub fn system_electron(cwd: &Path) -> OsString {
    env::var_os("PATH").as_deref().and_then(|path| versioned_on_path(path, cwd)).map_or_else(|| ELECTRON.into(), PathBuf::into_os_string)
}

/// 相对 PATH 按子进程的工作目录解释；档案维护助手会切换目录。
fn versioned_on_path(search: &OsStr, cwd: &Path) -> Option<PathBuf> {
    let dirs = || env::split_paths(search).map(|dir| if dir.is_absolute() { dir } else { cwd.join(dir) });
    if search_path(Path::new(ELECTRON), dirs()).is_ok() {
        return None;
    }
    dirs().find_map(versioned_in_dir)
}

/// 同目录按主版本数字选取，目录优先级仍由 PATH 决定。
fn versioned_in_dir(dir: PathBuf) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.filter_map(Result::ok).filter_map(candidate).max().and_then(|(_, path)| std::path::absolute(path).ok())
}

/// 整数解析接受加号，但运行时命令名只接受纯数字后缀。
fn candidate(entry: fs::DirEntry) -> Option<(u32, PathBuf)> {
    let name = entry.file_name();
    let suffix = name.to_str()?.strip_prefix(ELECTRON)?;
    if !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let major = suffix.parse().ok()?;
    let path = entry.path();
    check_executable(&path).ok()?;
    Some((major, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::system::write_fixture;
    use std::{io, os::unix::fs::PermissionsExt};

    // 这里只检测执行权限；开发和轻量包入口的测试会实际派生子进程。
    fn write_executable(dir: &Path, name: &str) -> io::Result<PathBuf> {
        let path = dir.join(name);
        write_fixture(&path, "")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        Ok(path)
    }

    #[test]
    fn versioned_electron_keeps_path_order_and_plain_priority() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let first = root.path().join("first");
        let later = root.path().join("later");
        fs::create_dir(&first)?;
        fs::create_dir(&later)?;
        let find = || versioned_on_path(OsStr::new("first:later"), root.path());
        assert_eq!(find(), None);
        let expected = write_executable(&first, "electron44")?;
        for name in ["electron43", "electron9", "electron+90", "electron99-helper"] {
            write_executable(&first, name)?;
        }
        // 后面的高版本和当前目录中不可执行的匹配项都不能遮住正确入口。
        write_executable(&later, "electron100")?;
        write_fixture(&first.join("electron999"), "")?;
        fs::create_dir(first.join("electron900"))?;
        write_fixture(&first.join(ELECTRON), "")?;
        assert_eq!(find(), Some(expected));
        write_executable(&later, ELECTRON)?;
        assert_eq!(find(), None);
        Ok(())
    }
}
