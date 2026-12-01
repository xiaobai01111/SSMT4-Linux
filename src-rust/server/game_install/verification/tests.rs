//! 测试不访问用户的库；正式索引、单独的游戏目录和真实的链接都位于临时磁盘目录。

use super::{INDEX, IndexWriter, Member, Sum, Verifier, index};
use crate::server::game_install::registry::Installed;
use std::{
    cell::Cell,
    fs::{self, File, rename as move_file, write as write_bytes},
    io,
    os::unix::fs::symlink,
    path::PathBuf,
};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    game: File,
    record: Installed,
    digest: String,
}
impl Fixture {
    fn new() -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let tree = dir.path().join("游戏");
        fs::create_dir(&tree)?;
        let game = File::open(&tree)?;
        // 保留实际活动目录 FD，确保测试不以绝对路径绕过安全打开逻辑。
        let record = Installed {
            job_id: 42,
            game_id: "game".into(),
            folder: "游戏".into(),
            channel: String::new(),
            quality: String::new(),
            version: "1".into(),
            entry: "开 始.exe".into(),
            plan_sha256: "a".repeat(64),
        };
        let mut file = File::create(dir.path().join(INDEX))?;
        // 使用生产写入器绑定登记，测试无需手写会逐渐过时的 JSONL。
        let mut out = IndexWriter::start(&mut file, (record.job_id, &record.game_id, &record.plan_sha256))?;
        // 两种源算法都保留各自宽度；入口是可执行文件也不运行它。
        write_bytes(tree.join(&record.entry), b"abc")?;
        write_bytes(tree.join("empty.pak"), b"")?;
        out.member(Member(&record.entry, 3, Sum::Md5("900150983cd24fb0d6963f7d28e17f72")))?;
        out.member(Member("empty.pak", 0, Sum::Sha256("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")))?;
        // 保存当时写入的摘要，后续改动文件时不重新计算它。
        let digest = out.finish()?;
        Ok(Self { dir, game, record, digest })
    }
    fn entry(&self) -> PathBuf {
        self.dir.path().join(&self.record.folder).join(&self.record.entry)
    }
    fn result(&self) -> io::Result<u64> {
        let file = File::open(self.dir.path().join(INDEX))?;
        index::inspect((&file, &self.digest), &self.record, &mut Verifier::new(&self.game, &|| false))
    }
}

#[test]
fn installed_sqlite_bytes_use_the_same_digest_and_task_binding() -> io::Result<()> {
    let f = Fixture::new()?;
    // 读取原索引的副本来模拟数据库返回值；夹具根仍然保留完整旧索引。
    let mut bytes = fs::read(f.dir.path().join(INDEX))?;
    let mut verifier = Verifier::new(&f.game, &|| false);
    assert_eq!(index::inspect_bytes((&bytes, &f.digest), &f.record, &mut verifier)?, 2);
    // 改一字节不触碰游戏，也不得退回正式根中仍然完好的旧清单。
    bytes[0] ^= 1;
    let error = index::inspect_bytes((&bytes, &f.digest), &f.record, &mut verifier).unwrap_err();
    // 明确检查认证提示，而非把任意 JSON 解析错误当作通过。
    assert!(error.to_string().contains("登记摘要"));
    Ok(())
}

#[test]
fn only_baselined_members_are_checked() -> io::Result<()> {
    let f = Fixture::new()?;
    let tree = f.dir.path().join(&f.record.folder);
    fs::create_dir(tree.join("存档"))?;
    // 未登记的扩展即使是失效链接也不能被遍历，Prefix 不是校验根的一部分。
    symlink("../Prefix", tree.join("mod"))?;
    assert_eq!(f.result()?, 2);
    // 等长篡改绕过简单的 stat 长度检查，失败提示必须指出具体成员。
    write_bytes(f.entry(), b"abd")?;
    assert!(f.result().unwrap_err().to_string().contains(&f.record.entry));
    fs::remove_file(f.entry())?;
    // 删除和等长篡改都报错，但文件不存在的状态须能传到上层。
    assert_eq!(f.result().unwrap_err().kind(), io::ErrorKind::NotFound);
    Ok(())
}

#[test]
fn prefix_receipt_only_verifies_its_declared_launcher() -> io::Result<()> {
    let mut f = Fixture::new()?;
    let drive = tempfile::tempdir()?;
    let exe = drive.path().join("Hub.exe");
    write_bytes(&exe, b"abc")?;
    // 与正文同名、同大小的副本不能在前缀入口被替换后替它通过校验。
    write_bytes(f.dir.path().join(&f.record.folder).join("Hub.exe"), b"abc")?;
    f.record.entry = "C:/Hub.exe".into();
    let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let disk = File::open(drive.path())?;
    let mut verify = Verifier::new(&f.game, &|| false);
    verify.drive = Some(&disk);
    let mut index_file = tempfile::tempfile()?;
    let mut out = IndexWriter::start(&mut index_file, (f.record.job_id, &f.record.game_id, &f.record.plan_sha256))?;
    out.member(Member(&f.record.entry, 3, Sum::Sha256(sha)))?;
    let digest = out.finish()?;
    let inspect = |file: &mut File, verifier: &mut Verifier<'_>, row: &Installed| {
        use std::io::Seek;
        file.rewind()?;
        index::inspect((file, &digest), row, verifier)
    };
    assert_eq!(inspect(&mut index_file, &mut verify, &f.record)?, 1);
    write_bytes(exe, b"abd")?;
    assert!(inspect(&mut index_file, &mut verify, &f.record).unwrap_err().to_string().contains("摘要"));
    // 即使清单摘要正确，也不能借一份收据读取 C: 中未声明的文件。
    f.record.entry = "C:/Other.exe".into();
    assert!(inspect(&mut index_file, &mut verify, &f.record).unwrap_err().to_string().contains("未获授权"));
    Ok(())
}

#[test]
fn wrong_digest_or_task_never_grants_a_path() -> io::Result<()> {
    let mut f = Fixture::new()?;
    // 清单和正式安装都可能还在，向另一个任务号重放同一组字节仍应拒绝。
    f.record.job_id += 1;
    assert!(f.result().unwrap_err().to_string().contains("不属于此安装"));
    // 即使无效正文能令 JSON 解析失败，也必须先报告认证错误，而非采信其中的任意名称。
    write_bytes(f.dir.path().join(INDEX), b"arbitrary replacement")?;
    assert!(f.result().unwrap_err().to_string().contains("登记摘要"));
    Ok(())
}

#[test]
fn same_bytes_through_links_are_not_owned() -> io::Result<()> {
    let f = Fixture::new()?;
    // 外部哨兵持有的字节恰好正确，拒绝原因须是边界而不是摘要不匹配。
    let other = f.dir.path().join("outside");
    move_file(f.entry(), &other)?;
    symlink(&other, f.entry())?;
    assert!(f.result().is_err());
    fs::remove_file(f.entry())?;
    // 硬链接必须单独用真实 inode 关系覆盖；无符号链接并不代表文件归属可确认。
    fs::hard_link(other, f.entry())?;
    assert!(f.result().is_err());
    Ok(())
}

#[test]
fn stop_is_observed_inside_a_large_member() -> io::Result<()> {
    let f = Fixture::new()?;
    let sparse = File::create(f.entry())?;
    sparse.set_len(8 * 1024 * 1024)?;
    let calls = Cell::new(0);
    // 第一次是文件前检查；把停止推迟到正文第二个块，不能等整个大文件散列结束。
    let stop = || {
        let n = calls.get() + 1;
        calls.set(n);
        n == 3
    };
    for hash in [Sum::Md5(""), Sum::Sha256("")] {
        calls.set(0);
        let result = Verifier::new(&f.game, &stop).member(Member(&f.record.entry, 8 * 1024 * 1024, hash));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
    Ok(())
}
