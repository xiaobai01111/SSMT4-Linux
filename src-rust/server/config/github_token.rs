//! 令牌单独存放在当前配置目录，不进入普通偏好快照或 global.conf 备份。

use super::{descriptor, invalid, storage};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
};

const LIMIT: usize = 256;
pub(super) const NAME: &str = "github.token";

fn checked(token: String) -> io::Result<String> {
    // 同时接受 classic 和 fine-grained PAT，不依赖前缀或某一代令牌的固定长度。
    if !(1..=LIMIT).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        return Err(invalid("GitHub 令牌格式无效"));
    }
    Ok(token)
}

pub(in crate::server) fn load() -> io::Result<Option<String>> {
    storage::with_user_directory(|dir| storage::read_optional(&descriptor(dir).join(NAME))?.map(checked).transpose())
}

fn save(input: impl Read) -> io::Result<bool> {
    // 独立的清除动作确保输入管道提前关闭时不会将已有令牌删除。
    let mut token = String::new();
    input.take(LIMIT as u64 + 1).read_to_string(&mut token)?;
    let token = checked(token)?;
    storage::with_user_directory(|dir| storage::replace((dir, NAME.as_ref()), &token))?;
    Ok(true)
}

fn clear() -> io::Result<bool> {
    storage::with_user_directory(|dir| storage::remove_token(dir, NAME))?;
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
