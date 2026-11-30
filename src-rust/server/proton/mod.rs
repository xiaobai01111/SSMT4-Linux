//! 安装与卸载使用版本标识，
//! 导入使用原生选择器返回的目录，下载源由原生端解析。

mod adoption;
mod archive;
mod cache;
mod catalog;
mod channel;
mod checksum;
mod discovery;
mod imports;
mod install;
mod jobs;
pub(crate) use jobs::DownloadJob;
pub(crate) use jobs::cache_scan;
mod kind;
mod layout;
mod legacy;
mod library;
mod model;
mod operation;
mod protocol;
mod registry;
mod removal;
mod sources;
mod stage;
mod steam;
mod workspace;

use crate::server::database::for_user as database;
pub(super) use cache::migrate_catalogs;
pub use channel::{SOCKET, download_center_host, with_install_socket};
use kind::Kind;
pub(crate) use library::installer_runtimes;
pub(crate) use registry::recovery as installation_recovery;
pub(crate) use registry::{cache_scan_root, check_relocation};
pub(crate) use sources::manifest_version;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
};

pub(crate) fn cache_release(
    manager: &crate::server::download::DownloadManager,
    root: &std::path::Path,
    request: &crate::server::cache_management::Release<'_>,
) -> io::Result<bool> {
    // 根级操作没有数字任务目录，必须按其自身的类别锁及安装登记复核。
    if request.expected.path.parent() == Some(root) {
        registry::release_root(root, request)
    } else {
        jobs::cache_release(manager, root, request)
    }
}

/// 回执以换行分帧，刷新文件写缓冲后 Electron 就能显示进度。
fn frame(out: &mut impl Write, value: serde_json::Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, &value)?;
    out.write_all(b"\n")?;
    out.flush()
}

/// 普通浏览优先读取缓存；只有用户指定刷新才在有效期内重新查询。
pub fn ui_proton(args: &[OsString], out: impl Write) -> io::Result<()> {
    ui(Kind::Proton, args, out)
}

/// DXVK 使用独立的来源和安装目录，共用宿主下载服务。
pub fn ui_dxvk(args: &[OsString], out: impl Write) -> io::Result<()> {
    ui(Kind::Dxvk, args, out)
}

/// VKD3D 可浏览源码版本；只有预编译的运行库可安装。
pub fn ui_vkd3d(args: &[OsString], out: impl Write) -> io::Result<()> {
    ui(Kind::Vkd3d, args, out)
}

fn ui(kind: Kind, args: &[OsString], out: impl Write) -> io::Result<()> {
    let words = args.iter().map(|s| s.to_str().unwrap_or_default()).collect::<Vec<_>>();
    match words.as_slice() {
        ["remote"] | ["remote", "--refresh"] => {
            serde_json::to_writer(out, &catalog::releases(kind, words.len() == 2)?)?;
        }
        ["local"] => serde_json::to_writer(out, &library::local(kind)?)?,
        [action, _] => return change_library((kind, action), &args[1], out),
        _ => return Err(io::Error::other(format!("{} 管理命令无效", kind.label()))),
    }
    Ok(())
}

fn change_library((kind, action): (Kind, &str), target: &OsStr, out: impl Write) -> io::Result<()> {
    // 标识限定为 ASCII，路径保留选择器传回的系统表示直到数据库登记。
    let id = target.to_str().unwrap_or_default();
    match action {
        "import" if kind == Kind::Proton => {
            let result = library::import(target.as_ref())?;
            return Ok(serde_json::to_writer(out, &result)?);
        }
        "install" if catalog::valid_id(id) => return start_install((kind, id), out),
        // 只有卸载按受管标识操作文件；移除登记按路径操作数据库，磁盘离线也能完成。
        "remove" => library::uninstall(kind, id)?,
        "forget" if kind == Kind::Proton => imports::forget(target.as_ref())?,
        _ => return Err(io::Error::other(format!("{} 管理命令无效", kind.label()))),
    }
    // 两种移除操作都以 null 确认完成，界面随后重新扫描本地目录。
    serde_json::to_writer(out, &())?;
    Ok(())
}

/// 观察端仅轮询自己的持久任务，标准输出中断不发送取消命令。
fn start_install(request: (Kind, &str), mut out: impl Write) -> io::Result<()> {
    if let Some(socket) = std::env::var_os(SOCKET) {
        return channel::observe(socket.as_ref(), request, &mut out);
    }
    crate::server::with_download_service(|m| channel::serve_socket(m, false, |socket| channel::observe(socket, request, &mut out)))
        .map_err(io::Error::other)?
}
