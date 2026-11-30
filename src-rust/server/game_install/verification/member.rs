//! 借用每行缓冲或冻结计划的原串，每个资产只保存路径、字节数和带算法标识的摘要。

use super::super::manifest::{Asset, Hash};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::server::game_install) enum Sum<'a> {
    Sha256(&'a str),
    Md5(&'a str),
}

// 元组的稳定字段次序也是磁盘 JSONL 格式；不写下载镜像和令牌，也不重复构造字符串。
#[derive(Clone, Copy, Deserialize, Serialize)]
pub(in crate::server::game_install) struct Member<'a>(pub &'a str, pub u64, #[serde(borrow)] pub Sum<'a>);

impl<'a> From<&'a Asset> for Member<'a> {
    fn from(a: &'a Asset) -> Self {
        // 借用冻结计划的摘要并保留算法标识，避免用字符串长度猜算法。
        let sum = match &a.hash {
            Hash::Sha256(h) => Sum::Sha256(h),
            Hash::Md5(h) => Sum::Md5(h),
        };
        Self(&a.path, a.size, sum)
    }
}
