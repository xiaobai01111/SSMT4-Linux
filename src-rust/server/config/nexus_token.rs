//! Nexus 凭据不进入资源、应用偏好或普通备份；宿主只回传配置状态。

use super::{descriptor, invalid, storage};
use std::io;

const NAME: &str = "nexus.token";

pub(in crate::server) fn load() -> io::Result<Option<String>> {
    storage::with_user_directory(|dir| storage::read_optional(&descriptor(dir).join(NAME)))
}

// 空输入是表单错误，不是删除指令；独立的清除操作不会误删已有密钥。
pub(in crate::server) fn save(token: &str) -> io::Result<()> {
    if !(1..=256).contains(&token.len()) || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(invalid("Nexus Mods API 密钥格式无效。"));
    }
    storage::with_user_directory(|dir| storage::replace((dir, NAME.as_ref()), token))
}

pub(in crate::server) fn clear() -> io::Result<()> {
    storage::with_user_directory(|dir| storage::remove_token(dir, NAME))
}
