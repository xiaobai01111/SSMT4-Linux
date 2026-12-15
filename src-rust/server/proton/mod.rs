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
mod version_library;
mod window;
mod workspace;

use crate::server::database::for_user as database;
pub(super) use cache::migrate_catalogs;
pub use channel::{LEGACY_SOCKET, SOCKET, download_center_host, with_install_socket};
use kind::Action;
pub(crate) use kind::{Kind, executable_candidates};
pub(crate) use library::installer_runtimes;
pub(crate) use registry::recovery as installation_recovery;
pub(crate) use registry::{cache_scan_root, check_relocation};
pub(crate) use sources::Manifest;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
};
pub use version_library::{ui_versions, valid_version_library_request};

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

// 启动和组件管理读取同一份安装登记，避免重新拉起桌面助手查询本地版本。
pub(crate) fn launch_versions(component: &str) -> io::Result<serde_json::Value> {
    let kind = Kind::resolve(component)?;
    Ok(library::local(kind)?["versions"].take())
}

/// 回执以换行分帧，刷新文件写缓冲后 Electron 就能显示进度。
fn frame(out: &mut impl Write, value: serde_json::Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, &value)?;
    out.write_all(b"\n")?;
    out.flush()
}

// 正式交付与活动安装共用声明校验。这里只读候选，不扫安装目录。
pub(super) fn validate_runtime() -> io::Result<()> {
    executable_candidates().map(drop)
}

// 历史账本读取时只检查持久标识语法，已撤下组件仍可显示。
pub fn valid_component_id(id: &str) -> bool {
    kind::valid_id(id)
}

/// 旧宿主命令使用持久标识寻址，候选名称不能单凭命令形状取得写租约。
pub fn declared_component_storage(id: &str) -> io::Result<bool> {
    if !kind::valid_id(id) {
        return Ok(false);
    }
    Ok(Kind::all()?.any(|kind| kind.id() == id))
}

/// 保留既有命令行入口，并按旧存储标识读取物理库。
pub fn ui_legacy_component(storage_id: &str, args: &[OsString], out: impl Write) -> io::Result<()> {
    let kind = Kind::resolve(storage_id)?;
    ui(kind, args, out)
}

// 旧命令保留可接收系统路径的入口，安装、查询和删除都使用同一权限集。
fn ui(kind: Kind, args: &[OsString], out: impl Write) -> io::Result<()> {
    let words = args.iter().map(|s| s.to_str().unwrap_or_default()).collect::<Vec<_>>();
    match words.as_slice() {
        ["remote"] | ["remote", "--refresh"] => {
            kind.require(Action::Remote)?;
            window::remote(catalog::releases(kind, words.len() == 2)?, out)
        }
        ["local"] => {
            kind.require(Action::Local)?;
            // 旧界面附带所允许的后续操作，而不是从目录是否为空判断权限。
            let mut value = library::local(kind)?;
            value["actions"] = kind.public()["actions"].take();
            Ok(serde_json::to_writer(out, &value)?)
        }
        ["can-import"] => {
            kind.require(Action::Import)?;
            Ok(serde_json::to_writer(out, &true)?)
        }
        [action, _] => change_library((kind, action), &args[1], out),
        _ => Err(io::Error::other(format!("{} 管理命令无效", kind.label()))),
    }
}

fn change_library((kind, action): (Kind, &str), target: &OsStr, out: impl Write) -> io::Result<()> {
    // 标识限定为 ASCII，路径保留选择器传回的系统表示直到数据库登记。
    let id = target.to_str().unwrap_or_default();
    match action {
        "import" => {
            kind.require(Action::Import)?;
            let result = library::import(kind, target.as_ref())?;
            return Ok(serde_json::to_writer(out, &result)?);
        }
        "install" if catalog::valid_id(id) => {
            kind.require(Action::Install)?;
            return start_install((kind, id), out);
        }
        "remove" if catalog::valid_id(id) => {
            kind.require(Action::Remove)?;
            library::uninstall(kind, id)?;
        }
        // 忘记外部版本仅按绝对登记键更新记录，复用发布目录锁。
        "forget" if std::path::Path::new(target).is_absolute() => {
            kind.require(Action::Forget)?;
            imports::forget_in_library(kind, target.as_ref())?;
        }
        _ => return Err(io::Error::other(format!("{} 管理命令无效", kind.label()))),
    }
    Ok(serde_json::to_writer(out, &())?)
}

/// 观察端仅轮询自己的持久任务，标准输出中断不发送取消命令。
fn start_install(request: (Kind, &str), mut out: impl Write) -> io::Result<()> {
    if let Some(socket) = std::env::var_os(SOCKET).or_else(|| std::env::var_os(LEGACY_SOCKET)) {
        return channel::observe(socket.as_ref(), request, &mut out);
    }
    crate::server::with_download_service(|m| channel::serve_socket(m, false, |socket| channel::observe(socket, request, &mut out)))?
}
