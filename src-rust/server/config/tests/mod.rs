//! 每个用例独占临时目录，重新打开时只共享真实磁盘状态。

mod backup;
mod games;
mod migration;
mod validation;

use super::*;
use std::{
    env, fs,
    os::unix::fs::MetadataExt,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(Config);

impl Fixture {
    fn new() -> io::Result<Self> {
        // 进程号区分并行的测试进程，计数器只需在本进程内分配唯一编号。
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = env::temp_dir().join(format!("ssmt4-config-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        // 独占创建能避免复用其他进程留下的测试数据。
        fs::create_dir(&root)?;
        Ok(Self(Config { root, _layout: None }))
    }

    fn global(&self) -> PathBuf {
        self.0.root.join("global.conf")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0.root).expect("清理测试配置目录");
    }
}

/// 直接预置字节，覆盖空文件和非法 UTF-8 等通过保存接口无法产生的输入。
fn seed(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let written = fs::write(path, bytes);
    at_path(path, written)
}

/// 重新构造管理器可验证读取结果来自磁盘，同时检查序列化是否保留字符。
#[test]
fn global_edits_survive_reopening_and_noop_saves() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.0.load(Scope::Global)?;
    let expected = fixture.0.save(Scope::Global, |fields| {
        fields.insert("label".into(), "  路径=a=b  ".into());
    })?;
    let inode = fs::metadata(fixture.global())?.ino();
    let reopened = Config { root: fixture.0.root.clone(), _layout: None };
    assert_eq!(reopened.load(Scope::Global)?, expected);
    assert_eq!(reopened.save(Scope::Global, |_| {})?, expected);
    // 即使两个管理器都访问了该文件，无修改时也不会用新 inode 替换旧文件。
    assert_eq!(fs::metadata(fixture.global())?.ino(), inode);
    Ok(())
}

/// 占用暂存路径即可稳定制造真实 I/O 错误，包括以高权限运行测试的情况。
#[test]
fn failed_staging_keeps_original_and_allows_retry() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let initial = fixture.0.save(Scope::Global, |fields| {
        fields.insert("label".into(), "原值".into());
    })?;
    let original = fs::read(fixture.global())?;
    let stage = fixture.global().with_added_extension("tmp");
    fs::create_dir(&stage)?;
    let edit = |fields: &mut Settings| {
        fields.insert("label".into(), "修改".into());
    };
    assert!(fixture.0.save(Scope::Global, edit).is_err());
    let after_failure = fs::read(fixture.global())?;
    assert_eq!(after_failure, original);
    assert_eq!(fixture.0.load(Scope::Global)?, initial);
    fs::remove_dir(stage)?;
    // 模拟进程崩溃遗留的半份暂存文件，重试时必须重新写入完整内容。
    seed(&fixture.global().with_added_extension("tmp"), "vers")?;
    assert_eq!(fixture.0.save(Scope::Global, edit)?["label"], "修改");
    Ok(())
}

/// 损坏与缺失必须产生不同结果，错误中还要能定位到对应的配置文件。
#[test]
fn malformed_or_unreadable_global_file_is_never_reset() -> io::Result<()> {
    let fixture = Fixture::new()?;
    for bytes in [b"".as_slice(), b"no delimiter", b"version=9\n", &[0xff]] {
        seed(&fixture.global(), bytes)?;
        let error = fixture.0.load(Scope::Global).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("global.conf"));
        let preserved = fs::read(fixture.global())?;
        assert_eq!(preserved, bytes);
    }
    Ok(())
}

/// 首次创建时写入默认值；已有文件缺字段时可直接使用默认值，无需改写用户文件。
#[test]
fn missing_fields_receive_only_their_scoped_defaults() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let game = Scope::Game("default");
    let fresh = fixture.0.load(game)?;
    assert_eq!(fresh["install_dir"], "");
    assert!(!fresh.contains_key("language"));
    let on_disk = fs::read_to_string(fixture.0.root.join("games/default.conf"))?;
    assert!(on_disk.contains("install_dir=\n"));

    // 手工省略 language，全局配置加载后仍需保留原文件的空格和字段布局。
    let partial = b"version=2\nlabel=  custom  \n";
    seed(&fixture.global(), partial)?;
    let fields = fixture.0.load(Scope::Global)?;
    assert_eq!(fields["language"], "zh-CN");
    assert_eq!(fields["label"], "  custom  ");
    let after_load = fs::read(fixture.global())?;
    assert_eq!(after_load, partial);
    Ok(())
}

/// 已设置的语言跨多次访问保持不变，显式删除后才恢复该字段的默认值。
#[test]
fn user_values_survive_until_explicitly_reset() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let updated = fixture.0.save(Scope::Global, |fields| {
        fields.insert("language".into(), "ja-JP".into());
        fields.insert("custom".into(), "保留".into());
    })?;
    assert_eq!(updated["language"], "ja-JP");
    assert_eq!(fixture.0.load(Scope::Global)?, updated);
    let reset = fixture.0.save(Scope::Global, |fields| {
        let removed = fields.remove("language");
        assert_eq!(removed.as_deref(), Some("ja-JP"));
    })?;
    assert_eq!(reset["language"], "zh-CN");
    assert_eq!(reset["custom"], "保留");
    // 再次读盘，验证恢复默认值和保留自定义字段是在同一次保存中完成的。
    assert_eq!(fixture.0.load(Scope::Global)?, reset);
    Ok(())
}
