//! 归档和向导都从已经交接的正文生成产物证明；
//! 部署工人负责保存索引和提交登记。

use super::{
    conflict, disk,
    seal::{self, Seal},
};
use crate::server::{
    download::hash_span,
    game_install::{
        manifest::{self, Install, Plan},
        progress::Meter,
        transfer::Stamp,
        verification::{IndexWriter, Member, Sum, hex_into},
    },
    task_cache,
};
use std::{
    fs::{File, Metadata},
    io,
    os::unix::fs::MetadataExt,
};

// 路径来自冻结的最终入口；
// 向导产物的入口必须还满足发布方的独立摘要约束。
pub(super) struct Entry<'a> {
    path: &'a str,
    prefix_path: Option<&'a str>,
    expected: Option<&'a str>,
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
        Self { path: &plan.entry, prefix_path: plan.install.prefix_entry(), expected }
    }

    pub(super) fn capture(
        self,
        (game, prefix, expected): (&File, &File, Option<disk::Id>),
        (writer, meter): (&mut IndexWriter<'_>, &mut Meter<'_>),
    ) -> io::Result<(Seal, Option<Stamp>)> {
        let mut output = Output { writer, meter, sum: String::with_capacity(64) };
        let mut found = false;
        let seal = seal::inspect((game, expected), false, |path, file, meta| {
            let name = path.to_str().ok_or_else(|| conflict("游戏正文名不是 UTF-8"))?;
            manifest::validate_path(name)?;
            let selected = name == self.path;
            found |= selected;
            output.member((name, file, meta), self.expected.filter(|_| selected))
        })?;
        let stamp = if found { None } else { Some(self.capture_prefix((game, prefix), &mut output)?) };
        output.meter.flush();
        Ok((seal, stamp))
    }

    fn capture_prefix(&self, (game, prefix): (&File, &File), output: &mut Output<'_, '_, '_>) -> io::Result<Stamp> {
        let path = self.prefix_path.ok_or_else(|| conflict(format!("缺少安装入口 {}", self.path)))?;
        // 只有正文入口确实不存在才改验 C:；不能把同名目录或不符的产物当成缺失。
        if disk::optional(disk::regular(game, self.path.as_ref()))?.is_some() {
            return Err(conflict(format!("验收期间安装入口 {} 已变更", self.path)));
        }
        let file = prefix_file(prefix, path)?;
        // 固定描述符上的状态约束散列结果，结束后再按受管路径确认未换绑。
        let stamp = Stamp::capture(&file)?;
        let meta = file.metadata()?;
        let name = prefix_name(path);
        // Prefix 不属于正文；索引只记录所选入口，不枚举 Wine 自身或其它安装文件。
        output.member((&name, &file, &meta), self.expected)?;
        if stamp != Stamp::capture(&prefix_file(prefix, path)?)? {
            return Err(conflict(format!("向导产物 C:/{path} 已变更")));
        }
        Ok(stamp)
    }
}

// 复用正文和入口的摘要缓冲，校验失败的索引不会从暂存文件移交。
struct Output<'a, 'index, 'progress> {
    writer: &'a mut IndexWriter<'index>,
    meter: &'a mut Meter<'progress>,
    sum: String,
}

impl Output<'_, '_, '_> {
    fn member(&mut self, (name, file, meta): (&str, &File, &Metadata), expected: Option<&str>) -> io::Result<()> {
        if meta.mode() & 0o022 != 0 {
            return Err(conflict(format!("游戏文件可被其他用户写入：{name}")));
        }
        let digest =
            hash_span(file, 0..meta.len(), &|| false).map_err(|e| io::Error::new(e.kind(), format!("读取安装产物 {name}：{e}")))?;
        hex_into(&digest, &mut self.sum);
        if expected.is_some_and(|s| !s.eq_ignore_ascii_case(&self.sum)) {
            return Err(conflict(format!("向导产物 {name} 与声明的 SHA-256 不符")));
        }
        self.writer.member(Member(name, meta.len(), Sum::Sha256(&self.sum)))?;
        self.meter.add(1, meta.len());
        Ok(())
    }
}

pub(super) fn prefix_name(path: &str) -> String {
    format!("C:/{path}")
}

fn prefix_file(prefix: &File, path: &str) -> io::Result<File> {
    // 固定本任务的 C: 根，绝不经过 Wine 盘符链接或用户的外部容器。
    task_cache::local_child(prefix, "drive_c".as_ref())
        .and_then(|drive| disk::regular(&drive, path.as_ref()))
        .map_err(|e| io::Error::new(e.kind(), format!("核对安装入口 C:/{path}：{e}")))
}

// 重放只验证已选入口的原状态，不能用后来出现的另一个产物补签。
pub(super) fn check_prefix(prefix: &File, path: &str, stamp: &Stamp) -> io::Result<()> {
    if stamp.restore(&prefix_file(prefix, path)?)?.is_none() {
        return Err(conflict(format!("向导产物 C:/{path} 已变更")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Entry, IndexWriter, Seal, Stamp, check_prefix, seal};
    use crate::server::game_install::progress::Stage;
    use std::{
        fs::{self, File, write as write_bytes},
        io::{self, Seek},
        os::unix::fs::symlink,
    };

    const GAME_PATH: &str = "setup-output.exe";
    const PREFIX_PATH: &str = "Program Files/Product/Launcher.exe";
    const SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn entry(prefix_path: Option<&str>) -> Entry<'_> {
        Entry { path: GAME_PATH, prefix_path, expected: Some(SHA) }
    }

    fn prefix_fixture() -> io::Result<(tempfile::TempDir, tempfile::TempDir, (File, File))> {
        let game = tempfile::tempdir()?;
        let prefix = tempfile::tempdir()?;
        let roots = (File::open(game.path())?, File::open(prefix.path())?);
        Ok((game, prefix, roots))
    }

    // 两个分支均读取生产写入的实际 JSONL，避免测试重复实现序列化。
    fn capture(entry: Entry<'_>, (game, prefix): (&File, &File)) -> io::Result<((Seal, Option<Stamp>), String)> {
        let mut staged = tempfile::tempfile()?;
        let mut writer = IndexWriter::start(&mut staged, (42, "game", "plan"))?;
        let meter = &mut super::Meter::start(&|_| {}, Stage::Hashing, (None, None));
        let product = entry.capture((game, prefix, None), (&mut writer, meter))?;
        writer.finish()?;
        staged.rewind()?;
        Ok((product, io::read_to_string(staged)?))
    }

    #[test]
    fn wizard_baseline_authenticates_entry_and_records_other_products() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let game = File::open(dir.path())?;
        write_bytes(dir.path().join(GAME_PATH), b"abc")?;
        write_bytes(dir.path().join("assets.pak"), b"")?;
        let ((before, prefix), text) = capture(entry(None), (&game, &game))?;
        // 正文基线不只证明入口；非入口产物被删也会破坏封印。
        assert!(text.contains("assets.pak") && text.contains("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));
        assert!(prefix.is_none());
        fs::remove_file(dir.path().join("assets.pak"))?;
        assert_ne!(before, seal::tree((&game, None), false)?);
        // 正文入口存在也不等于成功，仍必须符合发布方的独立摘要。
        write_bytes(dir.path().join(GAME_PATH), b"bad")?;
        assert!(capture(entry(None), (&game, &game)).is_err());
        Ok(())
    }

    #[test]
    fn wizard_prefix_baseline_records_and_replays_only_the_declared_member() -> io::Result<()> {
        let (game_dir, prefix_dir, (game, prefix)) = prefix_fixture()?;
        let drive = prefix_dir.path().join("drive_c");
        fs::create_dir_all(drive.join("Program Files/Product"))?;
        let exe = drive.join(PREFIX_PATH);
        write_bytes(game_dir.path().join("unrelated.exe"), b"abc")?;
        write_bytes(drive.join("unrelated.exe"), b"abc")?;
        let collect = || capture(entry(Some(PREFIX_PATH)), (&game, &prefix));
        // 即使两棵树已有同摘要的其它入口，也必须等声明的路径出现。
        assert!(collect().is_err());
        write_bytes(&exe, b"bad")?;
        assert!(collect().is_err());
        fs::remove_file(&exe)?;
        // 同名链接不是受管文件，即使链接目标内容完全匹配。
        symlink(drive.join("unrelated.exe"), &exe)?;
        assert!(collect().is_err());
        fs::remove_file(&exe)?;
        write_bytes(&exe, b"abc")?;
        // 正文正常入索引，附加的前缀条目仅为当前渠道的声明项。
        let ((_, stamp), text) = collect()?;
        assert_eq!(text.lines().count(), 3);
        assert!(text.contains("[\"unrelated.exe\",3,"));
        assert!(text.contains(&format!("[\"C:/{PREFIX_PATH}\",3,{{\"sha256\":\"{SHA}\"}}]")));
        let stamp = stamp.expect("C: product stamp");
        // Prefix 的其它文件可以变化，但已选入口的等长改写也要被识别。
        write_bytes(drive.join("unrelated.exe"), b"ignored change")?;
        check_prefix(&prefix, PREFIX_PATH, &stamp)?;
        write_bytes(&exe, b"bad")?;
        assert!(check_prefix(&prefix, PREFIX_PATH, &stamp).is_err());
        Ok(())
    }

    #[test]
    fn wizard_prefix_fallback_requires_an_absent_game_entry() -> io::Result<()> {
        let (game_dir, prefix_dir, (game, prefix)) = prefix_fixture()?;
        fs::create_dir(prefix_dir.path().join("drive_c"))?;
        write_bytes(prefix_dir.path().join("drive_c/Launcher.exe"), b"abc")?;
        let collect = || capture(entry(Some("Launcher.exe")), (&game, &prefix));
        // 默认装入 C: 时，受管正文目录可以完全为空。
        let ((_, stamp), text) = collect()?;
        assert!(stamp.is_some() && text.lines().count() == 2);
        let entry = game_dir.path().join(GAME_PATH);
        // 目录和摘要不符的普通文件都不能伪装成“不存在”。
        fs::create_dir(&entry)?;
        assert!(collect().is_err());
        fs::remove_dir(&entry)?;
        write_bytes(&entry, b"bad")?;
        assert!(collect().is_err());
        // 两个入口都符合摘要时仍登记 G:，不把 C: 加入本次索引。
        write_bytes(&entry, b"abc")?;
        let ((_, prefix), text) = collect()?;
        assert!(prefix.is_none() && !text.contains("C:/"));
        Ok(())
    }
}
