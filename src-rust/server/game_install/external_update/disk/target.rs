//! 正文摘要独立于下载媒介；Sophon 块的摘要不能替代重组后的整文件验证。

use super::{
    super::{invalid, sources::Sources},
    Location, Preimage, Stamp,
    evidence::{digest_at, digest_until},
};
use crate::server::game_install::{
    manifest::{ChunkFile, Hash, Install, Plan},
    verification::matches_hex,
};
use sha2::{Sha256, digest::Output};
use std::{fs::File, io};

// 借用计划，不再为每个目标复制镜像、路径或摘要。
pub(in crate::server::game_install::external_update) enum Table<'a> {
    Files(Sources<'a>),
    Blocks(&'a [ChunkFile]),
}

// 发布方的 MD5 可核对目标内容，但不能当作旧件或下载对象的身份证明。
#[derive(PartialEq, Eq)]
enum Sum<'a> {
    Md5(&'a str),
    Sha256(&'a str),
}

#[derive(PartialEq, Eq)]
pub(in crate::server::game_install::external_update) struct Target<'a> {
    pub path: &'a str,
    pub size: u64,
    hash: Sum<'a>,
}

impl<'a> Table<'a> {
    pub fn new(plan: &'a Plan) -> io::Result<Self> {
        match &plan.install {
            Install::Files {} | Install::PatcherPak { .. } => Ok(Self::Files(Sources::new(plan))),
            Install::Blocks { files, .. } => Ok(Self::Blocks(files)),
            _ => Err(invalid("外部更新只支持直接文件、Sophon 和 PatcherPak 正文")),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Files(files) => files.files(),
            Self::Blocks(files) => files.len(),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, Target<'a>)> + '_ {
        let slots = match self {
            Self::Files(files) => files.slots(),
            Self::Blocks(files) => files.len(),
        };
        (0..slots).filter_map(|index| self.member(index).map(|target| (index, target)))
    }

    // 索引的命名域是最终文件表，不把 Sophon 传输块混进扫描范围。
    pub fn member(&self, index: usize) -> Option<Target<'a>> {
        Some(match self {
            Self::Files(files) => {
                let member = files.get(index)?;
                let hash = match member.hash {
                    Hash::Md5(hash) => Sum::Md5(hash),
                    Hash::Sha256(hash) => Sum::Sha256(hash),
                };
                Target { path: member.path, size: member.size, hash }
            }
            Self::Blocks(files) => {
                let member = files.get(index)?;
                Target { path: &member.path, size: member.size, hash: Sum::Md5(&member.md5) }
            }
        })
    }
}

impl Target<'_> {
    // 一次扫描既判定当前目标又冻结变更证据；最终校验不额外生成旧件摘要。
    pub fn inspect(
        &self,
        (root, place): (&File, &Location<'_>),
        record: bool,
        report: &mut dyn FnMut(u64, u64),
    ) -> io::Result<(bool, Option<Preimage>)> {
        let Some((file, stamp)) = place.file()? else {
            // 缺失也是扫描过的成员，但没有可报告的本地长度或字节。
            report(0, 0);
            return Ok((false, None));
        };
        // 分母是已固定的本地长度，旧件可以比目标更长也可以更短。
        report(0, stamp.size);
        let mut bytes = |read| report(read, stamp.size);
        let (found, sha256) = self.compare((&file, stamp), (&|| false, &mut bytes))?;
        let preimage = (record && !found).then(|| self.before((&file, stamp), sha256, &mut bytes)).transpose()?;
        // 摘要完成不代表名称仍指向同一份内容，须在报完成前复核。
        place.check_current(root, self.path)?;
        place.require_file(Some(stamp))?;
        Ok((found, preimage))
    }

    fn before(&self, (file, stamp): (&File, Stamp), known: Option<Output<Sha256>>, bytes: &mut dyn FnMut(u64)) -> io::Result<Preimage> {
        let digest = match known {
            Some(digest) => digest,
            None if stamp.size != self.size => digest_at::<Sha256>(file, stamp.size, bytes)?,
            // 同长度 MD5 已报告整文件；补取 SHA-256 不再重复上报相同区间。
            None => digest_at::<Sha256>(file, stamp.size, &mut |_| {})?,
        };
        Ok(Preimage::from_digest(stamp, digest))
    }

    // 发布不订阅读量，但继续使用相同的文件长度、摘要和印记规则。
    pub fn matches(&self, file: &File, stamp: Stamp) -> io::Result<bool> {
        self.compare_interruptible((file, stamp), (&|| false, &mut |_| {}))
    }

    pub fn compare_interruptible(&self, source: (&File, Stamp), reading: (&dyn Fn() -> bool, &mut dyn FnMut(u64))) -> io::Result<bool> {
        self.compare(source, reading).map(|(found, _)| found)
    }

    fn compare(
        &self,
        (file, stamp): (&File, Stamp),
        (stop, bytes): (&dyn Fn() -> bool, &mut dyn FnMut(u64)),
    ) -> io::Result<(bool, Option<Output<Sha256>>)> {
        // 长度已不符时跳过目标摘要；只有预览会为旧件补取证据。
        if stamp.size != self.size {
            return Ok((false, None));
        }
        let result = match self.hash {
            Sum::Sha256(hash) => {
                // 同一份 SHA-256 也能证明旧件，无须再读一次相同字节。
                let digest = digest_until::<Sha256>(file, stamp.size, (stop, bytes))?;
                (matches_hex(&digest, hash), Some(digest))
            }
            Sum::Md5(hash) => (matches_hex(&digest_until::<md5::Md5>(file, stamp.size, (stop, bytes))?, hash), None),
        };
        // 只比较散列不足以识别并发写入，读完须与读取前的印记一致。
        stamp.check(file)?;
        Ok(result)
    }
}
