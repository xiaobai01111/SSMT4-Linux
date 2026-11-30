//! 安装索引可引用官方组件，冻结后每个输出只引用本任务校验过的压缩块。

use super::{Plan, hex, invalid, paths::Tree};
use serde::{Deserialize, Serialize};
use std::io;

// 官方摘要覆盖解码后的 protobuf，来源交付单单独绑定压缩字节及其 SHA-256。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SophonComponent {
    pub(crate) manifest: String,
    pub(crate) unpacked_bytes: u64,
    pub(crate) unpacked_md5: String,
    pub(crate) chunk_prefix: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChunkBlock {
    // 指向冻结 assets，而不是按正文文件名猜测压缩块位置。
    pub(crate) asset: usize,
    pub(crate) bytes: u64,
}

// 输出的证明与介质分开，不能把压缩块的摘要误当成安装后文件的摘要。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChunkFile {
    pub(crate) path: String,
    pub(crate) size: u64,
    pub(crate) md5: String,
    pub(crate) blocks: Vec<ChunkBlock>,
}

fn add_bytes(total: u64, bytes: u64) -> io::Result<u64> {
    total.checked_add(bytes).ok_or_else(|| invalid("Sophon 解包字节数超出上限"))
}

// 使用准确的输出大小预检磁盘，不能用已验证的压缩字节数替代。
pub(super) fn unpacked_bytes(files: &[ChunkFile]) -> io::Result<u64> {
    files.iter().try_fold(0, |sum, file| add_bytes(sum, file.size))
}

fn block_bytes(file: &ChunkFile, used: &mut [bool]) -> io::Result<u64> {
    // 顺序就是文件内的偏移顺序，累计长度同时拒绝空块和映射溢出。
    let mut total = 0;
    for block in &file.blocks {
        let entry = used.get_mut(block.asset).ok_or_else(|| invalid("Sophon 块编号越界"))?;
        if block.bytes == 0 {
            return Err(invalid("Sophon 计划中存在空块"));
        }
        *entry = true;
        total = add_bytes(total, block.bytes)?;
    }
    Ok(total)
}

fn validate_file(file: &ChunkFile, used: &mut [bool]) -> io::Result<()> {
    if !hex(&file.md5, 32) || block_bytes(file, used)? != file.size {
        return Err(invalid(format!("Sophon 文件摘要或长度无效：{}", file.path)));
    }
    Ok(())
}

pub(super) fn validate(plan: &Plan, files: &[ChunkFile], bytes: u64) -> io::Result<()> {
    let mut tree = Tree::default();
    let mut used = vec![false; plan.assets.len()];
    let mut entry = false;
    // 正文路径树独立于压缩块命名，两棵树都拒绝 Windows 下的路径冲突。
    for (i, file) in files.iter().enumerate() {
        if tree.add(&file.path, i)?.is_some() {
            return Err(invalid("Sophon 计划中存在重复文件"));
        }
        validate_file(file, &mut used)?;
        entry |= file.path == plan.entry;
    }
    // 不允许以未被输出引用的资产隐式增加联网请求或进度总量。
    if !entry || used.contains(&false) || unpacked_bytes(files)? != bytes {
        return Err(invalid("Sophon 安装入口、压缩块或解包总量不完整"));
    }
    Ok(())
}
