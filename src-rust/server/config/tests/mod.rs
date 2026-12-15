//! 每个用例独占临时目录，重新打开时只共享真实磁盘状态。

mod backup;
mod games;
mod migration;
mod validation;

use super::*;
use std::{
    env, fs,
    os::unix::fs::{MetadataExt, symlink},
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
        Self::reopen(root).map(Self)
    }

    fn reopen(root: PathBuf) -> io::Result<Config> {
        let directory = crate::server::filesystem::open_existing(&root)?;
        Ok(Config { root, directory, _layout: None })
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

/// 比较磁盘字节而非重新解析后的字段，以便发现意外覆盖和格式改写。
fn assert_bytes(path: &Path, expected: &[u8]) -> io::Result<()> {
    let actual = fs::read(path)?;
    assert_eq!(actual, expected, "{}", path.display());
    Ok(())
}

/// 配置发布使用原子替换，内容相同也可能已经替换了原件。
fn assert_unchanged(path: &Path, (expected, inode): (&[u8], u64)) -> io::Result<()> {
    assert_bytes(path, expected)?;
    assert_eq!(fs::metadata(path)?.ino(), inode, "{}", path.display());
    Ok(())
}

// 保持原件可检查，再用同名目录模拟被其他进程占用的目标。
fn replace_with_empty_directory(path: &Path, original: &Path) -> io::Result<()> {
    let archived = fs::rename(path, original);
    archived?;
    fs::create_dir(path)
}

// 先记录 inode，再读实际字节，验证后续操作是否替换了原件。
fn file_revision(path: &Path) -> io::Result<(Vec<u8>, u64)> {
    let inode = fs::metadata(path)?.ino();
    let bytes = fs::read(path)?;
    Ok((bytes, inode))
}

/// 原固定暂存名可以属于其他文件；每种碰撞都必须允许实际发布。
fn with_colliding_siblings(path: &Path, mut publish: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    let sibling = path.with_added_extension("tmp");
    let bytes = b"unrelated\xffbytes";
    seed(&sibling, bytes)?;
    let file_inode = fs::symlink_metadata(&sibling)?.ino();
    publish("file")?;
    assert_eq!(fs::symlink_metadata(&sibling)?.ino(), file_inode);
    assert_bytes(&sibling, bytes)?;

    let referent = sibling.with_added_extension("target");
    // 下一轮既保留原字节，又让同一个碰撞名变成不能覆盖的目录。
    replace_with_empty_directory(&sibling, &referent)?;
    let marker = sibling.join("keep");
    seed(&marker, bytes)?;
    let dir_inode = fs::symlink_metadata(&sibling)?.ino();
    let marker_inode = fs::metadata(&marker)?.ino();
    publish("directory")?;
    let directory = fs::symlink_metadata(&sibling)?;
    assert!(directory.is_dir());
    assert_eq!(directory.ino(), dir_inode);
    assert_eq!(fs::metadata(&marker)?.ino(), marker_inode);
    assert_bytes(&marker, bytes)?;

    fs::remove_file(marker)?;
    fs::remove_dir(&sibling)?;
    let target_name = referent.file_name().unwrap();
    symlink(target_name, &sibling)?;
    let link_inode = fs::symlink_metadata(&sibling)?.ino();
    publish("symlink")?;
    assert_eq!(fs::read_link(&sibling)?, Path::new(target_name));
    assert_eq!(fs::symlink_metadata(&sibling)?.ino(), link_inode);
    assert_eq!(fs::symlink_metadata(&referent)?.ino(), file_inode);
    assert_bytes(&referent, bytes)?;
    Ok(())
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
    let reopened = Fixture::reopen(fixture.0.root.clone())?;
    assert_eq!(reopened.load(Scope::Global)?, expected);
    assert_eq!(reopened.save(Scope::Global, |_| {})?, expected);
    // 即使两个管理器都访问了该文件，无修改时也不会用新 inode 替换旧文件。
    assert_eq!(fs::metadata(fixture.global())?.ino(), inode);
    Ok(())
}

// 发布时遇到无关的固定旧暂存名，不得更改任何兄弟条目。
#[test]
fn save_leaves_colliding_siblings_untouched() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let scope = Scope::Global;
    fixture.0.load(scope)?;
    with_colliding_siblings(&fixture.global(), |value| {
        let saved = fixture.0.save(scope, |fields| {
            fields.insert("label".into(), value.into());
        })?;
        assert_eq!(saved["label"], value);
        assert_eq!(fixture.0.load(scope)?, saved);
        Ok(())
    })
}

// 引用内容就算是合法设置，也没有授权写入另一个配置文件。
#[test]
fn save_refuses_a_symlink_to_valid_settings() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let path = fixture.global();
    let target = fixture.0.root.join("other.conf");
    let original = "version=2\nlanguage=fr\n";
    seed(&target, original)?;
    symlink("other.conf", &path)?;
    let link_inode = fs::symlink_metadata(&path)?.ino();
    let target_inode = fs::metadata(&target)?.ino();
    let error = fixture
        .0
        .save(Scope::Global, |fields| {
            fields.insert(LANGUAGE.into(), "de".into());
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(fs::read_link(&path)?, Path::new("other.conf"));
    assert_eq!(fs::symlink_metadata(&path)?.ino(), link_inode);
    assert_eq!(fs::read_to_string(&target)?, original);
    assert_eq!(fs::metadata(&target)?.ino(), target_inode);
    Ok(())
}

// 替换绝对路径后，已打开的管理器仍须在同一个目录中发布配置与备份。
#[test]
fn pinned_settings_and_backups_do_not_follow_the_replaced_directory() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let moved = tempfile::tempdir()?;
    let original = moved.path().join("original");
    replace_with_empty_directory(&fixture.0.root, &original)?;
    seed(&fixture.global(), "version=2\nlanguage=fr\n")?;

    fixture.0.save(Scope::Global, |fields| {
        fields.insert(LANGUAGE.into(), "de".into());
    })?;
    fixture.0.backup(Scope::Global)?;
    let original_content = fs::read_to_string(original.join("global.conf"))?;
    assert!(original_content.contains("language = \"de\"\n"));
    assert_bytes(&original.join("global.bak"), original_content.as_bytes())?;
    // 同名替代目录仍保留自己的配置，且不能出现来自旧句柄的备份。
    assert_eq!(fs::read_to_string(fixture.global())?, "version=2\nlanguage=fr\n");
    assert!(!fixture.0.root.join("global.bak").exists());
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
    assert!(on_disk.contains("install_dir = \"\"\n"));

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
