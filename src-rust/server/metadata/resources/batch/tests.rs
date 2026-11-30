//! 模拟多文件发布中断；旧账本在遇到未知第三态时必须原样保留。

use super::{journal::snapshot, *};
use crate::server::resource_version::ResourceVersion;
use crate::server::{
    filesystem::descriptor,
    metadata::resources::{INDEX, PACKAGE, TREE, tree_value},
    resource_updater::ledger::Ledger,
};
use std::fs;

#[test]
fn resumes_only_the_known_manifest_group() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = File::open(temp.path())?;
    fs::create_dir(temp.path().join("resource"))?;
    let replace = |path, bytes: &[u8]| fs::write(temp.path().join(path), bytes);
    // 模拟恢复新基线到仍保留旧整数清单的目录；暂存文本必须保留版本类型。
    replace(INDEX, b"version=\"1.0.0\"\nfiles=[]\n")?;
    replace(PACKAGE, &Ledger::new(ResourceVersion::SemVer([1, 0, 0])).to_bytes()?)?;
    let item = Item { kind: TREE.into(), key: "tree".into(), value: tree_value(&root, None)?.unwrap() };
    replace(INDEX, b"version=1\nfiles=[]\n")?;
    let legacy = Ledger::new(ResourceVersion::Legacy(1)).to_bytes()?;
    replace(PACKAGE, &legacy)?;
    let (stage, journal) = snapshot(&root, &item)?;
    assert_eq!(journal.files[0].path, INDEX);
    assert_eq!(journal.files[1].path, PACKAGE);
    let first = fs::read(descriptor(&stage).join("after-0"))?;
    replace(INDEX, &first)?;
    assert!(resumable(&root, &item)?);
    // 只模拟第一步已发布，再放入第三种内容；不能继续提交仍处前态的账本。
    let third_state = b"version=3\nfiles=[]\n";
    replace(INDEX, third_state)?;
    assert!(apply(&root, &item).is_err());
    // 拒绝时既不覆盖用户新写入的内容，也不提交依赖它的旧账本。
    let current = fs::read(temp.path().join(INDEX))?;
    assert_eq!(current, third_state.as_slice());
    let unchanged = fs::read(temp.path().join(PACKAGE))?;
    assert_eq!(unchanged, legacy);
    replace(INDEX, &first)?;
    apply(&root, &item)?;
    // 重放成功后活动日志消失，原账本仍在同卷归档中可取回。
    assert!(!resumable(&root, &item)?);
    let archived = fs::read(temp.path().join(&journal.archive).join("before-1"))?;
    assert_eq!(archived, legacy);
    assert_eq!(tree_value(&root, None)?, Some(item.value));
    Ok(())
}
