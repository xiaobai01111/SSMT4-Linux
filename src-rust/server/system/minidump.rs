//! 转储只能保存在当前桌面档案的私有子目录内。

use crate::server::filesystem::{directory_space, ensure_writable_mount, open_child, open_existing};
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const NAME: &str = "diagnostic-minidumps";
const REQUIRED: u64 = 256 * 1024 * 1024;

/// 桌面在取得本次同意后调用。命令行和请求正文均不携带目录。
pub fn ui_minidump(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    if !args.is_empty() || env::var_os("SSMT4_LOCAL_MINIDUMPS").as_deref() != Some(OsStr::new("1")) {
        return Err(io::Error::other("未启用本地转储"));
    }
    // Chromium 路径须能按 UTF-8 原样传回，无法表示的目录不能以替换字符代替。
    let profile = env::var("SSMT4_METADATA_PROFILE").map_err(|_| io::Error::other("缺少窗口档案"))?;
    let path = private_directory(Path::new(&profile))?;
    serde_json::to_writer(out, &serde_json::json!({ "path": path }))?;
    Ok(())
}

fn private_directory(profile: &Path) -> io::Result<PathBuf> {
    if !profile.is_absolute() {
        return Err(io::Error::other("无效的窗口档案"));
    }
    // 档案和转储目录都禁止跟随链接。既有目录不就地修改权限。
    let parent = open_existing(profile)?;
    let directory = open_child(&parent, Path::new(NAME)).map_err(|_| io::Error::other("转储目录权限不安全"))?;
    let meta = directory.metadata()?;
    if meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other("转储目录权限不安全"));
    }
    // 核验实际挂载和普通用户可用块数，排除保留空间。
    ensure_writable_mount(&directory)?;
    if !directory_space(&directory)?.has_enough_space(REQUIRED) {
        return Err(io::Error::other("转储可用空间不足"));
    }
    Ok(profile.join(NAME))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    #[test]
    fn creates_and_reuses_private_directory_only() -> io::Result<()> {
        let profile = tempfile::tempdir()?;
        let path = profile.path().join(NAME);
        assert_eq!(private_directory(profile.path())?, path);
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o700);
        assert_eq!(private_directory(profile.path())?, path);
        // 共享目录必须保留现场，用户手动修正后再开启。
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        assert!(private_directory(profile.path()).is_err());
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o755);
        Ok(())
    }

    #[test]
    fn refuses_links_at_either_level() -> io::Result<()> {
        // 打开上级链接时就应失败，连空目录也不能留在链接目标下。
        let profile = tempfile::tempdir()?;
        let alias = profile.path().join("alias");
        symlink(profile.path(), &alias)?;
        assert!(private_directory(&alias).is_err());
        assert!(!profile.path().join(NAME).exists());
        symlink(profile.path(), profile.path().join(NAME))?;
        assert!(private_directory(profile.path()).is_err());
        assert!(private_directory(Path::new("relative")).is_err());
        Ok(())
    }
}
