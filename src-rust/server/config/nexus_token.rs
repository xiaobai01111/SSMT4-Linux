//! Nexus 凭据不进入资源、应用偏好或普通备份；宿主只回传配置状态。

use super::{Config, descriptor, invalid, storage};
use std::{fs, io, path::Path};

// 目录锁和固定描述符与其他私有配置共用，发布时由 storage 保证 0600。
fn locked<T>(operation: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let config = Config::for_user()?;
    let directory = storage::lock_directory(config.directory())?;
    operation(&descriptor(&directory).join("nexus.token"))
}

pub(in crate::server) fn load() -> io::Result<Option<String>> {
    locked(storage::read_optional)
}

// 空输入是表单错误，不是删除指令；独立的清除操作不会误删已有密钥。
pub(in crate::server) fn save(token: &str) -> io::Result<()> {
    if !(1..=256).contains(&token.len()) || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(invalid("Nexus Mods API 密钥格式无效。"));
    }
    locked(|path| storage::replace(path, token))
}

pub(in crate::server) fn clear() -> io::Result<()> {
    locked(|path| match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    })
}
