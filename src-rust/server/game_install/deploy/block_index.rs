//! Sophon 成品按原有遍历顺序生成校验索引，文件数据只在重组时散列一次。

use super::{conflict, seal};
use crate::server::game_install::{
    archive::WrittenFiles,
    progress::Meter,
    transfer::Stamp,
    verification::{IndexWriter, Member, Sum, hex_into},
};
use std::{io, os::unix::fs::PermissionsExt};

pub(super) fn capture(
    writer: &mut IndexWriter<'_>,
    (root, mut written): (seal::Root<'_>, WrittenFiles<'_>),
    meter: &mut Meter<'_>,
) -> io::Result<seal::Seal> {
    let mut sum = String::with_capacity(64);
    let seal = seal::inspect(root, true, |path, file, meta| {
        let name = path.to_str().ok_or_else(|| conflict("游戏正文名不是 UTF-8"))?;
        // 只认本轮从目标 FD 取得的身份；等长改写、换绑和额外文件均不可沿用先前摘要。
        let (stamp, digest) = written.remove(name).ok_or_else(|| conflict(name))?;
        if meta.permissions().mode() & 0o022 != 0 || Stamp::capture(file)? != stamp {
            return Err(conflict(name));
        }
        hex_into(&digest, &mut sum);
        writer.member(Member(name, meta.len(), Sum::Sha256(&sum)))?;
        meter.add(1, meta.len());
        Ok(())
    })?;
    // 遍历只能发现多出的文件，剩余凭据给出重组以后消失的成员。
    if !written.is_empty() {
        return Err(conflict("重组产物缺失"));
    }
    meter.flush();
    Ok(seal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::game_install::progress::Stage;
    use std::{
        fs::{self, File},
        io::Write,
    };

    #[test]
    fn rewritten_member_cannot_reuse_streamed_digest() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = File::open(dir.path())?;
        let path = dir.path().join("game");
        let mut output = File::create(&path)?;
        output.write_all(b"a")?;
        let written = WrittenFiles::from([("game", (Stamp::capture(&output)?, [0; 32]))]);
        // 模拟重组完成到封印期间的等长替换。
        // 校验原 FD 的凭据不能给新对象签发索引。
        fs::remove_file(&path)?;
        let mut replacement = File::create_new(path)?;
        replacement.write_all(b"b")?;
        let mut index = tempfile::tempfile()?;
        let mut writer = IndexWriter::start(&mut index, (1, "game", "frozen"))?;
        // 对账阶段只计入已确认身份的条目。
        let mut meter = Meter::start(&|_| {}, Stage::Indexing, (None, None));
        assert!(capture(&mut writer, ((&root, None), written), &mut meter).is_err());
        Ok(())
    }
}
