//! 令牌单独存放在当前配置目录，不进入普通偏好快照或 global.conf 备份。

use super::{Config, descriptor, invalid, storage};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::Path,
};

const LIMIT: usize = 256;

// 与配置写入共用目录锁和 0600 原子替换，读取与清除均使用固定的目录句柄。
fn with_file<T>(operation: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let config = Config::for_user()?;
    let directory = storage::lock_directory(config.directory())?;
    operation(&descriptor(&directory).join("github.token"))
}

fn checked(token: String) -> io::Result<String> {
    // 同时接受 classic 和 fine-grained PAT，不依赖前缀或某一代令牌的固定长度。
    if !(1..=LIMIT).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        return Err(invalid("GitHub 令牌格式无效"));
    }
    Ok(token)
}

pub(in crate::server) fn load() -> io::Result<Option<String>> {
    with_file(|path| storage::read_optional(path)?.map(checked).transpose())
}

fn save(input: impl Read) -> io::Result<bool> {
    // 独立的清除动作确保输入管道提前关闭时不会将已有令牌删除。
    let mut token = String::new();
    input.take(LIMIT as u64 + 1).read_to_string(&mut token)?;
    let token = checked(token)?;
    with_file(|path| storage::replace(path, &token))?;
    Ok(true)
}

fn clear() -> io::Result<bool> {
    with_file(|path| match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    })?;
    Ok(false)
}

pub(super) fn command(args: &[OsString], output: impl Write) -> io::Result<()> {
    // 助手只返回是否已配置，凭据始终通过标准输入传入。
    let configured = match args {
        [] => load()?.is_some(),
        [action] if action == "save" => save(io::stdin().lock())?,
        [action] if action == "clear" => clear()?,
        _ => return Err(invalid("未知的 GitHub 令牌操作")),
    };
    Ok(serde_json::to_writer(output, &configured)?)
}
