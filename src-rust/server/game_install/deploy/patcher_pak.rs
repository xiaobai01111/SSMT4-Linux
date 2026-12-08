//! 展开的小文件先落入私有候选，独立大文件同卷移入，再按官方摘要验收整棵树。

use super::{conflict, disk, seal};
use crate::server::{
    download::object_identity,
    game_install::{
        manifest::{Asset, Hash, Pak, loose_files},
        progress::Meter,
        transfer::{Stamp, parent_of, verify_checksum},
        verification::{IndexWriter, Member, Sum},
    },
};
use rustix::fs::{RenameFlags, renameat_with};
use std::{collections::HashMap, fs::File, io, path::Path};

fn move_file((media, game): (&File, &File), path: &str) -> io::Result<()> {
    // 两边父目录已经同步，在同一挂载的固定句柄之间移动，不创建链接，也不覆盖。
    let from = parent_of(media, path, false)?;
    let to = parent_of(game, path, false)?;
    let leaf = Path::new(path).file_name().ok_or_else(|| conflict(path))?;
    if let Some(file) = disk::optional(disk::regular(&from, leaf.as_ref()))? {
        renameat_with(&from, leaf, &to, leaf, RenameFlags::NOREPLACE)?;
        // 保留原句柄到改名后，同名替换不能借此变成原始下载。
        let target = disk::regular(&to, leaf.as_ref())?;
        if object_identity(&file)? != object_identity(&target)? {
            return Err(conflict(path));
        }
    }
    // 源文件缺失时只允许按随后的冻结摘要恢复；同步两端使已移动成员可反复对账。
    to.sync_all()?;
    from.sync_all()
}

pub(super) fn prepare_merge<'a>(game: &File, loose: impl Iterator<Item = &'a Asset>) -> io::Result<()> {
    // 先持久化目标祖先目录，才允许进入可断点重放的改名阶段。
    for asset in loose {
        parent_of(game, &asset.path, true)?;
    }
    seal::tree((game, None), true).map(|_| ())
}

pub(super) fn relocate<'a>(roots: (&File, &File), loose: impl Iterator<Item = &'a Asset>) -> io::Result<()> {
    for asset in loose {
        move_file(roots, &asset.path).map_err(|e| io::Error::new(e.kind(), format!("移入独立文件 {}：{e}", asset.path)))?;
    }
    Ok(())
}

fn checked_member<'a>(file: &File, (path, bytes, hash): (&'a str, u64, &'a Hash)) -> io::Result<Member<'a>> {
    let before = Stamp::capture(file)?;
    // 先拒绝错误长度，不能散列冻结范围以外的字节。
    if file.metadata()?.len() != bytes {
        return Err(conflict(path));
    }
    // 文件改名会改变 ctime；最终基线必须对现在的普通文件重新核对官方摘要。
    let result = verify_checksum(file, (hash, bytes), &|| false);
    result.map_err(|e| io::Error::new(e.kind(), format!("验收 {path}：{e}")))?;
    if Stamp::capture(file)? != before {
        return Err(conflict(path));
    }
    let sum = match hash {
        Hash::Md5(value) => Sum::Md5(value),
        Hash::Sha256(value) => Sum::Sha256(value),
    };
    Ok(Member(path, bytes, sum))
}

fn expected_files<'a>((assets, packs): (&'a [Asset], &'a [Pak])) -> HashMap<&'a str, (u64, &'a Hash)> {
    // 分包对象本身不属于本体；索引只接收独立文件与明确列出的产物。
    let loose = loose_files(assets, packs).map(|item| (item.path.as_str(), (item.size, &item.hash)));
    let packed = packs.iter().flat_map(|pak| &pak.members).map(|item| (item.path.as_str(), (item.size, &item.hash)));
    loose.chain(packed).collect()
}

pub(super) fn capture(
    (writer, meter): (&mut IndexWriter<'_>, &mut Meter<'_>),
    (game, expected_root): (&File, disk::Id),
    media: (&[Asset], &[Pak]),
) -> io::Result<seal::Seal> {
    let mut expected = expected_files(media);
    // 使用原有封印遍历，同时证明当前路径集合和校验索引来自同一棵树。
    let seal = seal::inspect((game, Some(expected_root)), false, |path, file, _| {
        let (name, (size, hash)) = path.to_str().and_then(|name| expected.remove_entry(name)).ok_or_else(|| conflict(path.display()))?;
        writer.member(checked_member(file, (name, size, hash))?)?;
        meter.add(1, size);
        Ok(())
    })?;
    // 遍历发现额外文件；剩余预期则说明有文件从未生成或已被移走。
    if !expected.is_empty() {
        return Err(conflict("分包部署产物缺失"));
    }
    meter.flush();
    Ok(seal)
}
