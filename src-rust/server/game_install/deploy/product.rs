//! 归档和向导都从已经交接的正文生成产物证明；
//! 部署工人负责保存索引和提交登记。

use super::{
    conflict,
    seal::{self, Seal},
};
use crate::server::{
    download::hash_span,
    game_install::{
        manifest::{self, Install, Plan},
        progress::Meter,
        verification::{IndexWriter, Member, Sum, hex_into},
    },
};
use std::{fs::File, io, os::unix::fs::MetadataExt};

// 路径来自冻结的最终入口；
// 向导产物的入口必须还满足发布方的独立摘要约束。
pub(super) struct Entry<'a> {
    path: &'a str,
    expected: Option<&'a str>,
    found: bool,
}
impl<'a> Entry<'a> {
    pub(super) fn from_plan(plan: &'a Plan) -> Self {
        // 清单验证要求两类向导都有声明的入口摘要；
        // 直接解包则以原始校验过的卷为来源。
        let expected = match &plan.install {
            Install::Installer { entry_sha256, .. } | Install::Archive { entry_sha256: Some(entry_sha256), .. } => {
                Some(entry_sha256.as_str())
            }
            _ => None,
        };
        Self { path: &plan.entry, expected, found: false }
    }

    fn observe(&mut self, name: &str, digest: &str) -> io::Result<()> {
        if name != self.path {
            return Ok(());
        }
        if self.expected.is_some_and(|s| !s.eq_ignore_ascii_case(digest)) {
            return Err(conflict(format!("向导产物 {name} 与声明的 SHA-256 不符")));
        }
        self.found = true;
        Ok(())
    }

    pub(super) fn capture(mut self, writer: &mut IndexWriter<'_>, game: &File, meter: &mut Meter<'_>) -> io::Result<Seal> {
        // 重用十六进制缓冲；
        // 每个属性表和散列都来自 seal 固定的同一普通文件描述符。
        let mut sum = String::with_capacity(64);
        let seal = seal::inspect(game, false, |path, file, meta| {
            let name = path.to_str().ok_or_else(|| conflict("游戏正文名不是 UTF-8"))?;
            manifest::validate_path(name)?;
            if meta.mode() & 0o022 != 0 {
                return Err(conflict(format!("游戏文件可被其他用户写入：{name}")));
            }
            let digest =
                hash_span(file, 0..meta.len(), &|| false).map_err(|e| io::Error::new(e.kind(), format!("读取安装产物 {name}：{e}")))?;
            hex_into(&digest, &mut sum);
            self.observe(name, &sum)?;
            writer.member(Member(name, meta.len(), Sum::Sha256(&sum)))?;
            meter.add(1, meta.len());
            Ok(())
        })?;
        if !self.found {
            return Err(conflict(format!("缺少安装入口 {}", self.path)));
        }
        meter.flush();
        Ok(seal)
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, IndexWriter, seal};
    use crate::server::game_install::progress::Stage;
    use std::{
        fs::{self, File, write as write_bytes},
        io::{self, Read, Seek},
    };

    #[test]
    fn wizard_baseline_authenticates_entry_and_records_other_products() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let game = File::open(dir.path())?;
        write_bytes(dir.path().join("setup-output.exe"), b"abc")?;
        write_bytes(dir.path().join("assets.pak"), b"")?;
        // 生产捕获入口：普通文件的预期摘要已知，
        // 向导生成的额外文件没有下载清单。
        let entry = |sha| Entry { path: "setup-output.exe", expected: Some(sha), found: false };
        let mut staged = tempfile::tempfile()?;
        let mut writer = IndexWriter::start(&mut staged, (42, "game", "plan"))?;
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let mut meter = super::Meter::start(&|_| {}, Stage::Hashing, (None, None));
        let before = entry(expected).capture(&mut writer, &game, &mut meter)?;
        // 最终清单记载的是所有本体文件的内容摘要，而不是只保留入口的成功标记。
        writer.finish()?;
        staged.rewind()?;
        let mut text = String::new();
        staged.read_to_string(&mut text)?;
        assert!(text.contains("assets.pak") && text.contains("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));
        // 恢复只能核对原封印；
        // 删掉非入口产物、或提供不符的入口摘要都应失败。
        fs::remove_file(dir.path().join("assets.pak"))?;
        assert_ne!(before, seal::tree(&game, false)?);
        let mut other = tempfile::tempfile()?;
        let mut writer = IndexWriter::start(&mut other, (42, "game", "plan"))?;
        assert!(entry("wrong").capture(&mut writer, &game, &mut meter).is_err());
        Ok(())
    }
}
