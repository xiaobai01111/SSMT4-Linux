//! 只按冻结清单从 PatcherPak 复制原始正文；不解释容器内部的路径或执行字段。

use super::{invalid, tree::Tree};
use crate::server::game_install::{
    manifest::{Pak, PakMember},
    progress::{Meter, Report, Stage},
    transfer::Verified,
};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

fn expand_member(tree: &mut Tree<'_>, input: &mut File, member: &PakMember) -> io::Result<u64> {
    let mut target = tree.destination(&member.path, false)?.ok_or_else(|| invalid("缺少分包成员输出"))?;
    // offset 指向正文而不是成员头。Take 保证不写出该成员范围，也不分配整成员缓冲。
    input.seek(SeekFrom::Start(member.offset))?;
    let n = io::copy(&mut input.take(member.size), &mut target)?;
    if n != member.size {
        return Err(invalid("分包成员提前结束"));
    }
    Ok(n)
}

pub(in crate::server::game_install) fn extract(
    verified: &Verified,
    packs: &[Pak],
    (target, bytes, report): (&File, u64, Report<'_>),
) -> io::Result<()> {
    // 只有阶段日志认领的空目录可接收解包输出；恢复由部署层处理。
    let mut tree = Tree::new(target, ".")?;
    let count = packs.iter().map(|pack| pack.members.len()).sum();
    let mut meter = Meter::start(report, Stage::Extracting, (Some(count), Some(bytes)));
    for pack in packs {
        // 每个整包只打开一次，已验证内容与镜像选择仍由传输层持有。
        let mut input = verified.open_member(pack.asset())?;
        for member in &pack.members {
            let n =
                expand_member(&mut tree, &mut input, member).map_err(|e| io::Error::new(e.kind(), format!("解包 {}：{e}", member.path)))?;
            // 成功写完实际范围才增加条目数；未完成的成员不计入解包成果。
            meter.wrote(n);
            meter.add(1, n);
        }
    }
    meter.flush();
    Ok(())
}
