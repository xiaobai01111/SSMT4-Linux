//! 只有开发桌面选择工作树。宿主固定绝对路径，助手不依赖自己的工作目录。
use std::{
    env, io,
    num::NonZeroU16,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

static ROOT: OnceLock<io::Result<Option<PathBuf>>> = OnceLock::new();
pub const RESOURCE_ENV: &str = "SSMT4_WORKTREE_RESOURCES";
const PORT_ENV: &str = "SSMT4_DESKTOP_PORT";

/// 打开存储会话前选择一次。静态桌面即使继承了开发窗口的环境也不用工作树。
pub fn select_desktop_resources(develop: bool) -> io::Result<()> {
    let root = if cfg!(debug_assertions) && develop { Some(real_resource(env::current_dir()?.join("resource"))?) } else { None };
    ROOT.set(Ok(root)).map_err(|_| io::Error::other("桌面资源目录已经选定"))
}

fn real_resource(path: PathBuf) -> io::Result<PathBuf> {
    if !path.is_absolute() || path.parent().is_none() || path.components().any(|part| part == Component::ParentDir) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "开发资源目录必须是项目内的绝对路径"));
    }
    super::filesystem::open_existing(&path)
        .map_err(|error| io::Error::new(error.kind(), format!("无法打开开发资源目录 {}：{error}", path.display())))?;
    Ok(path)
}

fn inherited_resources(supervisor: bool) -> io::Result<Option<PathBuf>> {
    if !cfg!(debug_assertions) {
        return Ok(None);
    }
    let Some(path) = env::var_os(RESOURCE_ENV) else { return Ok(None) };
    if !supervisor && desktop_port()?.is_none() {
        return Ok(None);
    }
    real_resource(path.into()).map(Some)
}

fn desktop_port() -> io::Result<Option<NonZeroU16>> {
    let Some(port) = env::var_os(PORT_ENV) else { return Ok(None) };
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "开发桌面端口无效");
    Ok(Some(port.to_str().ok_or_else(invalid)?.parse().map_err(|_| invalid())?))
}

/// 独立安装监督器由下载宿主直接派生，不经过 Electron，也不持有开发服务端口。
pub(crate) fn select_installer_resources() {
    ROOT.get_or_init(|| inherited_resources(true));
}

// 已声明开发会话却无法核验时，不允许存储操作改用生产目录。
pub(super) fn storage_resources() -> io::Result<Option<&'static Path>> {
    match ROOT.get_or_init(|| inherited_resources(false)) {
        Ok(root) => Ok(root.as_deref()),
        Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
    }
}

// 清空环境的原生助手必须复用已确认的工作树。发布构建不会继承这两个设置。
pub(crate) fn pass_worker_resources(command: &mut std::process::Command) -> io::Result<()> {
    if let Some(root) = storage_resources()? {
        let port = desktop_port()?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "缺少开发桌面端口"))?;
        command.env(RESOURCE_ENV, root).env(PORT_ENV, port.to_string());
    }
    Ok(())
}

/// 助手只消费开发宿主传给窗口的绝对路径，发布构建不解释开发环境变量。
pub fn development_resources() -> Option<&'static Path> {
    storage_resources().ok().flatten()
}
