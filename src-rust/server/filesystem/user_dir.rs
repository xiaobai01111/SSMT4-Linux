//! 区分应用存储基目录与用户 HOME，创建子目录时逐级打开父目录句柄。

use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, mkdirat, openat, openat2};
use rustix::io::Errno;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub(super) const DATA: &str = ".SSMT4-Linux";
pub(super) const CONFIG: &str = "config";
pub(super) const LOGS: &str = "logs";

// 日志固定在当前环境的默认数据根，不读可迁移的活动布局。
pub(super) fn logs_path(base: &Path) -> PathBuf {
    base.join(DATA).join(LOGS)
}

// NOFOLLOW 与 DIRECTORY 合用，保证打开的末级组件为目录。
const DIRECTORY: OFlags = OFlags::DIRECTORY.union(OFlags::CLOEXEC).union(OFlags::NOFOLLOW);

pub(crate) fn user_home() -> io::Result<PathBuf> {
    canonical_home(std::env::var_os("HOME").as_deref().map(Path::new))
}

/// 宿主和助手从同一工作树定位开发存储，不能用助手自己的 cwd，也不改系统 HOME。
pub(crate) fn storage_base() -> io::Result<PathBuf> {
    match super::super::development::storage_resources()? {
        Some(resources) => resources.parent().map(Path::to_path_buf).ok_or_else(|| io::Error::other("开发资源目录缺少项目根目录")),
        None => user_home(),
    }
}

/// HOME 必须是可解析的绝对目录；解析 HOME 自身的别名后，以实际目录为锚点。
fn canonical_home(home: Option<&Path>) -> io::Result<PathBuf> {
    let home = home.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "未设置 HOME"))?;
    if !home.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "HOME 必须是绝对路径"));
    }
    // 缺失目录、链接环及权限错误沿用系统的 I/O 错误。
    let home = home.canonicalize()?;
    if !home.metadata()?.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotADirectory, "HOME 必须是目录"));
    }
    Ok(home)
}

/// 新目录只给所有者权限；创建之前逐级验证父目录。
pub(super) fn ensure_directory(path: &Path) -> io::Result<File> {
    // 基目录的祖先若已被替换成链接则停止，不能向别处创建应用数据。
    let parent_path = path.parent().ok_or_else(|| io::Error::other("目录不能是文件系统根"))?;
    let parent = open_existing(parent_path)?;
    open_child(&parent, Path::new(path.file_name().ok_or_else(|| io::Error::other("目录名为空"))?))
}

/// 同一个只读目录描述符支持加锁和同步，打开时禁止任何上级路径经过链接。
pub(crate) fn open_existing(path: &Path) -> io::Result<File> {
    Ok(File::from(openat2(CWD, path, DIRECTORY, Mode::empty(), ResolveFlags::NO_SYMLINKS)?))
}

/// 每次只接受一个原始目录名，禁止绝对路径、上级组件和带斜杠的别名。
pub(crate) fn open_child(parent: &File, name: &Path) -> io::Result<File> {
    if name.file_name() != Some(name.as_os_str()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "子目录必须是单个目录名"));
    }
    // 新目录项先同步到父目录，再向调用方交付可使用的子目录。
    match mkdirat(parent, name, Mode::RWXU) {
        Ok(()) => parent.sync_all()?,
        Err(Errno::EXIST) => (),
        Err(error) => return Err(error.into()),
    }
    // 另一进程可能先创建同名条目；只接受实际目录，链接和普通文件均报错。
    open_existing_child(parent, name)
}

pub(super) fn open_existing_child(parent: &File, name: &Path) -> io::Result<File> {
    Ok(openat(parent, name, DIRECTORY, Mode::empty())?.into())
}

#[cfg(test)]
mod tests {
    use super::super::UserDirs;
    use super::*;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };

    /// 无效 HOME 不应产生任何默认存储位置；普通文件也不能充当 HOME。
    #[test]
    fn rejects_missing_empty_relative_nonexistent_and_non_directory_homes() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        // 具备所有者权限的现有文件也必须被判为无效目录。
        let file = tempfile::NamedTempFile::new_in(temp.path())?;
        let missing = temp.path().join("missing");
        for path in [None, Some(Path::new("")), Some(Path::new("relative")), Some(&missing), Some(file.path())] {
            assert!(canonical_home(path).is_err());
        }
        Ok(())
    }

    /// 查询不创建业务目录；正式引导后分别打开已登记的数据根和配置根。
    #[test]
    fn computes_paths_without_creating_unused_directories() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dirs = UserDirs::at(temp.path())?;
        assert_eq!(dirs.data_dir(), temp.path().join(".SSMT4-Linux"));
        assert_eq!(dirs.config_dir(), dirs.data_dir().join("config"));
        assert!(!dirs.data_dir().try_exists()?);
        super::super::locations::initialize_for_test(temp.path())?;
        let data = dirs.open_data_dir()?;
        let config = dirs.open_config_dir(&data)?;
        assert_eq!(config.metadata()?.ino(), fs::metadata(dirs.config_dir())?.ino());
        Ok(())
    }

    /// 只给子进程注入相互冲突的 HOME 和 XDG，避免并行测试共享环境变量。
    #[test]
    fn current_uses_home_even_with_an_absolute_xdg() -> io::Result<()> {
        use std::{env, process::Command};
        if let Some(expected) = env::var_os("SSMT4_TEST_EXPECT_DATA_DIR") {
            assert_eq!(UserDirs::current()?.data_dir(), Path::new(&expected));
            return Ok(());
        }
        let home = tempfile::tempdir()?;
        let output = Command::new(env::current_exe()?)
            .args(["--exact", "server::filesystem::user_dir::tests::current_uses_home_even_with_an_absolute_xdg"])
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("elsewhere"))
            .env("SSMT4_TEST_EXPECT_DATA_DIR", home.path().join(DATA))
            .output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        assert_eq!(fs::read_dir(home.path())?.count(), 0);
        Ok(())
    }

    /// 子目录拼接和打开都在边界内，悬空链接也不能重定向首次创建。
    #[test]
    fn refuses_traversal_and_redirected_storage() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dirs = UserDirs::at(temp.path())?;
        super::super::locations::initialize_for_test(temp.path())?;
        let parent = dirs.open_data_dir()?;
        for name in ["", ".", "..", "../other", "/absolute", "a/b"] {
            assert_eq!(open_child(&parent, Path::new(name)).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        let archived = fs::rename(dirs.config_dir(), temp.path().join("original-config"));
        archived?;
        symlink(temp.path(), dirs.config_dir())?;
        assert!(dirs.open_config_dir(&parent).is_err());
        let other = tempfile::tempdir()?;
        let linked = UserDirs::at(other.path())?;
        symlink(temp.path(), linked.data_dir())?;
        assert!(linked.open_data_dir().is_err());
        Ok(())
    }
}
