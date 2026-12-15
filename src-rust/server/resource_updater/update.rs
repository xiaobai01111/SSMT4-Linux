//! 子清单按总索引顺序独立发布，所有登记项成功处理后才发布总索引版本。

use super::{
    gate::{confirm_version, fetch_index, probe_version},
    git_source::Source,
    invalid,
    manifest::{INDEX, child_id, validate_remote},
    progress,
};
use crate::server::resource_version::ResourceVersion;
use std::io;

/// 持有恢复和更新所用的锁，版本查询取自已核对的账本。
pub(super) trait Publisher {
    /// 仅在本地没有登记该子项时返回 None，其他读取或一致性错误会中止更新。
    fn version(&self, path: &str) -> io::Result<Option<ResourceVersion>>;

    /// 返回成功时，活动清单与账本已一致，后续子项失败也不会撤销此项。
    fn publish(&mut self, path: &str, bytes: &[u8], version: ResourceVersion) -> io::Result<()>;
}

/// 本地总索引缺失属于账本异常。新登记的子项可以在本轮首次发布。
/// 总索引最后提交，未完成的子清单不能因此被标为已更新。
pub(super) fn apply(source: &impl Source, store: &mut impl Publisher, extra: usize) -> io::Result<()> {
    progress::current("resource");
    let local = store.version(INDEX)?.ok_or_else(|| invalid("本地账本缺少总索引版本"))?;
    // 只有较旧的总索引不再提供可用路径。
    let Some(snapshot) = fetch_index(source, local)? else {
        progress::manifests(1 + extra);
        progress::finished("resource", Some(local));
        return Ok(());
    };
    let index = &snapshot.index;
    progress::manifests(1 + extra + index.files.len());
    // 每项分别提交。中途失败时，下次仍能以原总索引版本继续比较剩余项。
    for path in &index.files {
        let name = child_id(path)?;
        progress::current(name);
        let current = store.version(path)?;
        let version = if index.permits_child(local, current) { apply_child(source, store, (path, current))? } else { current };
        progress::finished(name, version);
    }
    progress::current("resource");
    // 不提前推进索引；上一轮可能只完成了列表前部的子清单。
    if index.version > local {
        store.publish(INDEX, &snapshot.bytes, index.version)?;
    }
    progress::finished("resource", Some(index.version.max(local)));
    Ok(())
}

// 路径与刚核验的本地版本一起传递，首次登记不重复检查磁盘上的同名文件。
fn apply_child(
    source: &impl Source,
    store: &mut impl Publisher,
    (path, current): (&str, Option<ResourceVersion>),
) -> io::Result<Option<ResourceVersion>> {
    let target = probe_version(source, path)?;
    if current.is_some_and(|version| target <= version) {
        return Ok(current);
    }
    // 新发现和已有的清单共用完整性检查，正文版本匹配后才能发布。
    let bytes = source.read_full_file(path)?;
    let actual =
        validate_remote(path, &bytes).map_err(|error| io::Error::new(error.kind(), format!("验证资源 {path} 的完整清单失败: {error}")))?;
    // 正文版本与探测值一致才进入持久化步骤。
    confirm_version(path, target, actual)?;
    store.publish(path, &bytes, target)?;
    Ok(Some(target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ResourceVersion::{Legacy, SemVer};
    use std::{
        cell::RefCell,
        collections::{BTreeMap, VecDeque},
    };

    const PROTON: &str = "Proton/sources.toml";
    const DXVK: &str = "Dxvk/sources.toml";
    const VKD3D: &str = "Vkd3d/sources.toml";
    const NEW: &str = "Experimental/sources.toml";
    // 空来源列表是合法清单，用于单独验证资源发布版本。
    const CHILD_ZERO: &[u8] = b"version = 0\nsources = []\n";
    const CHILD_FOUR: &[u8] = b"version = 4\nsources = []\n";
    const CHILD_FIVE: &[u8] = b"version = 5\nsources = []\n";
    // 远端顺序由登记列表决定，已有子项并非按名称排序或在实现中固定。
    const THROUGH_VKD3D: &[u8] = b"version = 3\nfiles = [\"Proton/sources.toml\", \"Dxvk/sources.toml\", \"Vkd3d/sources.toml\"]\n";
    const THROUGH_DXVK: &[u8] = b"version = 3\nfiles = [\"Proton/sources.toml\", \"Dxvk/sources.toml\"]\n";
    const NEW_INDEX: &[u8] = b"version = 3\nfiles = [\"Experimental/sources.toml\"]\n";

    // 将头部和正文作为独立操作记录，精确验证全文读取的条件。
    #[derive(Debug, PartialEq)]
    enum ReadKind {
        Header,
        Full,
    }

    struct Reply {
        kind: ReadKind,
        path: &'static str,
        bytes: Vec<u8>,
    }

    impl Reply {
        // 合成的探测文本只包含发布版本，正文供真实清单验证器处理。
        fn header(path: &'static str, version: impl std::fmt::Display) -> Self {
            Self { kind: ReadKind::Header, path, bytes: format!("version = {version}\n").into_bytes() }
        }

        // 包含实际 TOML 格式，发现结构错误时应在进入 Publisher 之前停止。
        fn body(path: &'static str, body: &[u8]) -> Self {
            Self { kind: ReadKind::Full, path, bytes: body.to_vec() }
        }
    }

    // Source 以共享引用读取，夹具仍需要推进预期的读操作序列。
    struct Remote(RefCell<VecDeque<Reply>>);

    impl Remote {
        fn new(sequence: impl Into<VecDeque<Reply>>) -> Self {
            Self(RefCell::new(sequence.into()))
        }

        fn respond(&self, kind: ReadKind, path: &str) -> io::Result<Vec<u8>> {
            // 未列出的读取立即失败，旧版与同版的正文都不应被索取。
            let next = self.0.borrow_mut().pop_front().expect("发生了额外的读取");
            assert_eq!((next.kind, next.path), (kind, path));
            Ok(next.bytes)
        }

        fn assert_consumed(&self) {
            assert!(self.0.borrow().is_empty(), "预期的读操作未发生");
        }
    }

    impl Source for Remote {
        fn read_header_3_lines(&self, path: &str) -> io::Result<Vec<u8>> {
            self.respond(ReadKind::Header, path)
        }

        fn read_full_file(&self, path: &str) -> io::Result<Vec<u8>> {
            self.respond(ReadKind::Full, path)
        }
    }

    // 本地版本与发布记录相互独立，可检查旧版保留及提交次序。
    struct Local {
        versions: BTreeMap<String, ResourceVersion>,
        published: Vec<(String, Vec<u8>)>,
    }

    impl Local {
        fn new(versions: &[(&str, u64)]) -> Self {
            Self { versions: versions.iter().map(|(path, version)| (path.to_string(), Legacy(*version))).collect(), published: Vec::new() }
        }
    }

    impl Publisher for Local {
        fn version(&self, path: &str) -> io::Result<Option<ResourceVersion>> {
            let current = self.versions.get(path);
            Ok(current.copied())
        }

        fn publish(&mut self, path: &str, bytes: &[u8], version: ResourceVersion) -> io::Result<()> {
            // 记录传入的原始正文及提交顺序，验证责任留给 apply。
            self.versions.insert(path.to_owned(), version);
            self.published.push((path.to_owned(), bytes.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn updates_only_higher_versions_and_keeps_index_last() -> io::Result<()> {
        // 其余两个子项只有探测读请求，且各自旧版本保留。
        let source = Remote::new([
            Reply::header(INDEX, 3),
            Reply::body(INDEX, THROUGH_VKD3D),
            Reply::header(PROTON, 4),
            Reply::body(PROTON, CHILD_FOUR),
            Reply::header(DXVK, 3),
            Reply::header(VKD3D, 4),
        ]);
        let mut local = Local::new(&[(INDEX, 2), (PROTON, 1), (DXVK, 3), (VKD3D, 5)]);
        apply(&source, &mut local, 0)?;
        source.assert_consumed();
        assert_eq!(local.published, [(PROTON.to_owned(), CHILD_FOUR.to_vec()), (INDEX.to_owned(), THROUGH_VKD3D.to_vec())]);
        assert_eq!(local.version(PROTON)?, Some(Legacy(4)));
        assert_eq!(local.version(DXVK)?, Some(Legacy(3)));
        assert_eq!(local.version(VKD3D)?, Some(Legacy(5)));
        assert_eq!(local.version(INDEX)?, Some(Legacy(3)));
        Ok(())
    }

    #[test]
    fn newer_release_index_does_not_authorize_an_older_child() -> io::Result<()> {
        // 更高远端索引允许检查子项，不代表其每个子项都可覆盖本地。
        let index = b"version = '1.10.0'\nfiles = ['Proton/sources.toml', 'Dxvk/sources.toml']\n";
        let proton = b"version = '1.10.0'\nsources = []\n";
        let source = Remote::new([
            Reply::header(INDEX, "'1.10.0'"),
            Reply::body(INDEX, index),
            Reply::header(PROTON, "'1.10.0'"),
            Reply::body(PROTON, proton),
            // Dxvk 的历史整数即使更大也不能获得正文读取。
            Reply::header(DXVK, 99),
        ]);
        let mut local = Local::new(&[]);
        local.versions.extend([INDEX, PROTON, DXVK].map(|path| (path.to_owned(), SemVer([1, 9, 0]))));
        apply(&source, &mut local, 0)?;
        source.assert_consumed();
        assert_eq!(local.published, [(PROTON.to_owned(), proton.to_vec()), (INDEX.to_owned(), index.to_vec())]);
        assert_eq!(local.version(PROTON)?, Some(SemVer([1, 10, 0])));
        assert_eq!(local.version(DXVK)?, Some(SemVer([1, 9, 0])));
        Ok(())
    }

    #[test]
    fn new_index_entry_uses_validated_body_even_at_version_zero() -> io::Result<()> {
        // 未登记子项没有本地版本，不能用 0 作为缺失时的默认值。
        let source =
            Remote::new([Reply::header(INDEX, 3), Reply::body(INDEX, NEW_INDEX), Reply::header(NEW, 0), Reply::body(NEW, CHILD_ZERO)]);
        let mut local = Local::new(&[(INDEX, 2)]);
        apply(&source, &mut local, 0)?;
        source.assert_consumed();
        let child_version = local.version(NEW)?;
        assert_eq!(child_version, Some(Legacy(0)));
        assert_eq!(local.published, [(NEW.to_owned(), CHILD_ZERO.to_vec()), (INDEX.to_owned(), NEW_INDEX.to_vec())]);
        Ok(())
    }

    #[test]
    fn keeps_completed_child_when_later_body_version_changes() -> io::Result<()> {
        let source = Remote::new([
            Reply::header(INDEX, 3),
            Reply::body(INDEX, THROUGH_DXVK),
            Reply::header(PROTON, 4),
            Reply::body(PROTON, CHILD_FOUR),
            Reply::header(DXVK, 4),
            Reply::body(DXVK, CHILD_FIVE),
        ]);
        let mut local = Local::new(&[(INDEX, 2), (PROTON, 1), (DXVK, 3)]);
        // 两个候选都可解析，后者正文版本不同会保留先前独立提交。
        let error = apply(&source, &mut local, 0).unwrap_err();
        assert!(error.to_string().contains(DXVK));
        source.assert_consumed();
        assert_eq!(local.published, [(PROTON.to_owned(), CHILD_FOUR.to_vec())]);
        assert_eq!(local.version(PROTON)?, Some(Legacy(4)));
        assert_eq!(local.version(DXVK)?, Some(Legacy(3)));
        // 旧总索引仍允许下一轮重试留下的子项。
        assert_eq!(local.version(INDEX)?, Some(Legacy(2)));
        Ok(())
    }

    #[test]
    fn rejects_new_child_with_invalid_body() -> io::Result<()> {
        // 整数版本可匹配，但子清单的 sources 仍须是列表。
        let malformed = b"version = 1\nsources = 1\n";
        let source =
            Remote::new([Reply::header(INDEX, 3), Reply::body(INDEX, NEW_INDEX), Reply::header(NEW, 1), Reply::body(NEW, malformed)]);
        let mut local = Local::new(&[(INDEX, 2)]);
        assert!(apply(&source, &mut local, 0).is_err());
        source.assert_consumed();
        assert!(local.published.is_empty());
        assert_eq!(local.version(NEW)?, None);
        assert_eq!(local.version(INDEX)?, Some(Legacy(2)));
        Ok(())
    }

    #[test]
    fn unchanged_explicit_index_allows_registered_upgrades_only() -> io::Result<()> {
        // 来源没有树接口，显式列表中的老条目仍能升级，新条目必须等待索引升版。
        let source = Remote::new([
            Reply::header(INDEX, 3),
            Reply::body(INDEX, THROUGH_DXVK),
            Reply::header(PROTON, 4),
            Reply::body(PROTON, CHILD_FOUR),
        ]);
        let mut local = Local::new(&[(INDEX, 3), (PROTON, 1)]);
        apply(&source, &mut local, 0)?;
        source.assert_consumed();
        assert_eq!(local.published, [(PROTON.to_owned(), CHILD_FOUR.to_vec())]);
        assert_eq!(local.version(INDEX)?, Some(Legacy(3)));
        Ok(())
    }
}
