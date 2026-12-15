//! 只使用资源登记的凭据键。令牌不写入业务数据库、数据备份或 IPC 回执。

use super::{descriptor, github_token, invalid, storage};
use crate::server::game_install::manifest::valid_id;
use serde::Deserialize;
use std::io;

// 资源只提供稳定键。固定扩展名由宿主用于本地配置隔离。
#[derive(Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(try_from = "String")]
pub(in crate::server) struct Key(String);

impl TryFrom<String> for Key {
    type Error = &'static str;

    fn try_from(key: String) -> Result<Self, Self::Error> {
        let name = format!("{key}.token");
        if file_key(&name).is_none() {
            return Err("Mod 账号凭据标识无效或已被宿主保留。");
        }
        Ok(Self(name))
    }
}

impl Key {
    pub(in crate::server) fn load(&self) -> io::Result<Option<String>> {
        storage::with_user_directory(|dir| storage::read_optional(&descriptor(dir).join(&self.0)))
    }

    // 空白或缺失不是清除命令，只有显式清除能删除旧令牌。
    pub(in crate::server) fn save(&self, token: &str) -> io::Result<()> {
        if !valid(token) {
            return Err(invalid("Mod 来源 API 密钥格式无效。"));
        }
        storage::with_user_directory(|dir| storage::replace((dir, self.0.as_ref()), token))
    }

    pub(in crate::server) fn clear(&self) -> io::Result<()> {
        storage::with_user_directory(|dir| storage::remove_token(dir, &self.0))
    }
}

// 凭据将用作请求头，拒绝会破坏线上字段边界的字符。
pub(in crate::server) fn valid(token: &str) -> bool {
    (1..=256).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_graphic())
}

// 恢复检查只识别文件名，包括已经退役的来源，不跟随目录项或读取凭据。
pub(in crate::server) fn file_key(name: &str) -> Option<&str> {
    name.strip_suffix(".token").filter(|key| name != github_token::NAME && valid_id(key))
}
