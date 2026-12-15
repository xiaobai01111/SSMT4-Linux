//! 版本库公共标识、操作权限和持久身份由同一份资源声明解析。

mod request;

use super::{Kind, catalog, imports, kind::Action, library, window};
pub(super) use request::valid_component_id;
pub use request::valid_version_library_request;
use request::{Change, Command};
use std::{
    ffi::OsString,
    io::{self, Write},
};

pub(super) fn storage_for(id: &str, action: Action) -> io::Result<Kind> {
    // 下载宿主先检查公开 ID 的作用域，持久任务和收据沿用稳定的存储身份。
    let kind = Kind::resolve_public(id)?;
    kind.require(action)?;
    Ok(kind)
}

pub fn ui_versions(args: &[OsString], out: impl Write) -> io::Result<()> {
    let words = args.iter().map(|arg| arg.to_str().ok_or_else(invalid)).collect::<io::Result<Vec<_>>>()?;
    if words == ["catalog"] {
        // 维护查询只投影显示与权限数据，无需读取用户安装目录。
        return Ok(serde_json::to_writer(out, &Kind::all()?.map(Kind::public).collect::<Vec<_>>())?);
    }
    let (id, command) = Command::from_args(&words).ok_or_else(invalid)?;
    let kind = storage_for(id, command.action())?;
    reply(kind, command, out)
}

fn reply(kind: Kind, command: Command<'_>, out: impl Write) -> io::Result<()> {
    let value = match command {
        Command::Remote { refresh } => return window::remote(catalog::releases(kind, refresh)?, out),
        Command::Local => library::local(kind)?,
        // 选择器只在授权时打开。实际导入请求仍会核对声明及目录锁。
        Command::CanImport => true.into(),
        Command::Change(change) => mutate(kind, change)?,
    };
    Ok(serde_json::to_writer(out, &value)?)
}

fn mutate(kind: Kind, change: Change<'_>) -> io::Result<serde_json::Value> {
    // 忘记外部版本只动登记，卸载受管版本则需要核对安装收据。
    match change {
        Change::Import(path) => library::import(kind, path),
        Change::Forget(path) => imports::forget_in_library(kind, path).map(|()| serde_json::Value::Null),
        Change::Remove(id) => library::uninstall(kind, id).map(|()| serde_json::Value::Null),
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "版本库请求参数无效。")
}
