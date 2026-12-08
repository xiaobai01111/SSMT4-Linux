//! 原地更新读取冻结媒体表，不把 PatcherPak 容器当作可下载的正文成员。

use super::invalid;
use crate::server::{
    download::SourceRange,
    game_install::manifest::{Asset, Hash, Install, Pak, Plan},
};
use std::io;

pub(super) struct Source<'a> {
    pub(super) path: &'a str,
    pub(super) size: u64,
    pub(super) hash: &'a Hash,
    pub(super) urls: &'a [String],
    pub(super) range: Option<SourceRange>,
}

pub(super) struct Sources<'a> {
    assets: &'a [Asset],
    packs: &'a [Pak],
}

impl<'a> Sources<'a> {
    // 普通文件仍只查资产表；只有分包计划能把容器映射成成员。
    pub(super) fn new(plan: &'a Plan) -> Self {
        let packs = match &plan.install {
            Install::PatcherPak { packs, .. } => packs.as_slice(),
            _ => &[],
        };
        Self { assets: &plan.assets, packs }
    }

    // 容器仍占据原序号，避免在冻结清单中移动后来资产的身份。
    pub(super) fn slots(&self) -> usize {
        self.assets.len() + self.packs.iter().map(|pack| pack.members.len()).sum::<usize>()
    }

    // 用户看到的文件总数不含传输容器。
    pub(super) fn files(&self) -> usize {
        self.slots() - self.packs.len()
    }

    /// 原资产序号保持不变；分包容器留空，正文成员按冻结清单的顺序追加。
    pub(super) fn get(&self, index: usize) -> Option<Source<'a>> {
        if let Some(asset) = self.assets.get(index) {
            return (!self.packs.iter().any(|pack| pack.asset() == index)).then_some(Source {
                path: &asset.path,
                size: asset.size,
                hash: &asset.hash,
                urls: &asset.urls,
                range: None,
            });
        }
        let mut relative = index - self.assets.len();
        // 正文成员仅共享所在容器的来源与总长，摘要和偏移来自独立成员登记。
        for pack in self.packs {
            if let Some(member) = pack.members.get(relative) {
                let asset = self.assets.get(pack.asset())?;
                return Some(Source {
                    path: &member.path,
                    size: member.size,
                    hash: &member.hash,
                    urls: &asset.urls,
                    range: Some(SourceRange { start: member.offset, total: asset.size }),
                });
            }
            relative -= pack.members.len();
        }
        None
    }

    pub(super) fn download(&self, index: usize) -> Option<Source<'a>> {
        // 空成员由发布器在本地生成，不能构造会覆盖相邻成员的零长 Range。
        self.get(index).filter(|source| source.range.is_none() || source.size != 0)
    }

    pub(super) fn bytes(&self, selected: &[usize]) -> io::Result<u64> {
        // 预览累计的是实际要取回的字节，不把完整包体积计入待下载量。
        selected.iter().try_fold(0u64, |sum, &index| {
            let source = self.download(index).ok_or_else(|| invalid("外部更新选中的介质序号无效"))?;
            sum.checked_add(source.size).ok_or_else(|| invalid("更新下载量溢出"))
        })
    }
}
