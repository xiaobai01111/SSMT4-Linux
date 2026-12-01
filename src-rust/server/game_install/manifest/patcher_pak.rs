//! 分包只授权从已验证介质中复制指定区间，文件名和摘要都来自冻结计划。

use super::{Asset, Hash, Plan, hex, invalid, paths::Tree};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pak {
    // 明确引用媒体表中的序号，不能从名称、扩展名或 URL 识别分包。
    pub(super) asset: usize,
    pub(in crate::server::game_install) members: Vec<PakMember>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PakMember {
    // 成品名和内容凭据独立于整包资源；成员从不自己联网。
    pub(in crate::server::game_install) path: String,
    pub(in crate::server::game_install) offset: u64,
    pub(in crate::server::game_install) size: u64,
    pub(in crate::server::game_install) hash: Hash,
}

impl Pak {
    pub(in crate::server::game_install) fn asset(&self) -> usize {
        self.asset
    }

    // 区间已按偏移排列；空文件可以存在，但不能在另一个文件的范围内。
    fn output_bytes(&self, asset: &Asset) -> io::Result<u64> {
        if self.members.is_empty() || asset.size == 0 {
            return Err(invalid(format!("分包没有介质或成员：{}", asset.path)));
        }
        let mut total = 0;
        let mut end = 0;
        for item in &self.members {
            end = item.end_within(end, asset.size)?;
            total += item.size;
        }
        // 已证实不重叠且均在 asset.size 内，各段之和不可能溢出。
        Ok(total)
    }
}

impl PakMember {
    // 区间在接单前闭合；恢复也从同一冻结计划重复验证。
    fn end_within(&self, previous: u64, capacity: u64) -> io::Result<u64> {
        let last = self.offset.checked_add(self.size).filter(|end| *end <= capacity);
        if self.offset < previous || !matches!(&self.hash, Hash::Md5(sum) if hex(sum, 32)) {
            return Err(invalid(format!("分包成员区间重叠或摘要无效：{}", self.path)));
        }
        last.ok_or_else(|| invalid(format!("分包成员超出介质：{}", self.path)))
    }
}

pub(in crate::server::game_install) fn loose_files<'a>(assets: &'a [Asset], packs: &[Pak]) -> impl Iterator<Item = &'a Asset> {
    // 未被声明为分包的资产就是独立正文，保留原文件路径。
    let packed: HashSet<_> = packs.iter().map(|pack| pack.asset).collect();
    assets.iter().enumerate().filter_map(move |(index, asset)| (!packed.contains(&index)).then_some(asset))
}

fn output_bytes(assets: &[Asset], packs: &[Pak]) -> io::Result<u64> {
    let mut seen = HashSet::new();
    let mut bytes = 0u64;
    for pack in packs {
        let asset = assets.get(pack.asset).ok_or_else(|| invalid("分包介质序号越界"))?;
        if !seen.insert(pack.asset) {
            return Err(invalid("同一分包介质被重复声明"));
        }
        bytes = bytes.checked_add(pack.output_bytes(asset)?).ok_or_else(|| invalid("分包展开总量溢出"))?;
    }
    Ok(bytes)
}

fn check_paths(plan: &Plan, packs: &[Pak]) -> io::Result<()> {
    let files = loose_files(&plan.assets, packs).map(|item| (item.path.as_str(), item.size));
    let members = packs.iter().flat_map(|pak| &pak.members).map(|item| (item.path.as_str(), item.size));
    let mut tree = Tree::default();
    let mut entry = false;
    // 用同一 Windows 路径树检查独立文件和分包成员，序号只用于识别重复。
    for (i, (path, size)) in files.chain(members).enumerate() {
        if tree.add(path, i)?.is_some() {
            return Err(invalid(format!("游戏正文路径重复：{path}")));
        }
        entry |= size > 0 && path == plan.entry;
    }
    entry.then_some(()).ok_or_else(|| invalid("分包部署缺少已声明的游戏入口"))
}

pub(super) fn validate(plan: &Plan, packs: &[Pak], bytes: u64) -> io::Result<()> {
    // unpackedBytes 只为分包额外生成的产物预留容量，独立文件不会再复制一份。
    if packs.is_empty() || output_bytes(&plan.assets, packs)? != bytes {
        return Err(invalid("分包介质缺失或展开总量不符"));
    }
    check_paths(plan, packs)
}
