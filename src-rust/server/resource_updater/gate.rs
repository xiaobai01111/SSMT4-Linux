//! 固定提交决定本轮清单列表；显式列表随总索引升版，自动发现允许同版新增。

use super::{
    git_source::Source,
    invalid,
    manifest::{INDEX, Index, header_version},
};
use crate::server::resource_version::ResourceVersion;
use std::io;

#[derive(Debug)]
// 版本门禁先于正文下载。Snapshot 保留待发布原字节，不重新编码远端清单。
// 自动发现与显式文件表用同一提交，而不从工作树或缓存补齐缺项。
// 本机账本在探测期间仍是唯一的版本比较基线。
pub(super) struct Snapshot {
    pub index: IndexPlan,
    pub bytes: Vec<u8>,
}

// 预览缓存只保存参与版本比较的字段，发布仍需读取并验证原始 TOML。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct IndexPlan {
    pub version: ResourceVersion,
    pub files: Vec<String>,
    automatic: bool,
}

impl IndexPlan {
    // 只在总索引升版时放行已登记项；同版自动发现不能绕过已有版本门禁。
    pub fn permits_child(&self, local_index: ResourceVersion, local_child: Option<ResourceVersion>) -> bool {
        self.version > local_index || (self.version == local_index && self.automatic && local_child.is_none())
    }
}

/// 低版来源不能贡献新项；无法枚举文件树的旧来源同版时也不读取索引正文。
pub(super) fn fetch_index(source: &impl Source, local: ResourceVersion) -> io::Result<Option<Snapshot>> {
    let target = probe_version(source, INDEX)?;
    if target < local || (target == local && !source.supports_discovery()) {
        return Ok(None);
    }
    let snapshot = read_index(source, target)?;
    // 同版只有自动发现的未登记清单可加入，显式列表仍由索引升版授权。
    Ok(snapshot.index.permits_child(local, None).then_some(snapshot))
}

/// 手动检测和实际升级都从固定提交解析索引，保留原始字节供发布时使用。
pub(super) fn read_index(source: &impl Source, target: ResourceVersion) -> io::Result<Snapshot> {
    let bytes = source.read_full_file(INDEX)?;
    let index = Index::from_bytes(&bytes)?;
    confirm_version(INDEX, target, index.version)?;
    // 显式列表沿用发布方的顺序；缺少列表时在同一提交的文件树中发现清单。
    let automatic = index.files.is_none();
    let files = match index.files {
        Some(files) => files,
        None => source.discover_files()?,
    };
    Ok(Snapshot { index: IndexPlan { version: target, files, automatic }, bytes })
}

// 子清单复用同样的前三行解析规则，错误需要包含具体登记项。
pub(super) fn probe_version(source: &impl Source, path: &str) -> io::Result<ResourceVersion> {
    let bytes = source.read_header_3_lines(path)?;
    // 来源只提供前三行。解析错误带路径，方便定位多个登记项中的坏清单。
    header_version(&bytes).map_err(|error| io::Error::new(error.kind(), format!("探测资源 {path} 的版本失败: {error}")))
}

pub(super) fn confirm_version(path: &str, expected: ResourceVersion, actual: ResourceVersion) -> io::Result<()> {
    // 完整清单的发布版本必须与本轮预检相符，传输途中换版时拒绝发布。
    if expected != actual {
        return Err(invalid(format!("资源 {path} 预检版本为 {expected}，完整清单版本为 {actual}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::resource_updater::manifest::HEADER_LIMIT;
    use ResourceVersion::{Legacy, SemVer};
    use std::cell::RefCell;

    // 读取记录有意保留头部、正文两步，能验证低版本时避免全文读取。
    #[derive(Debug, PartialEq)]
    enum Read {
        Header,
        Full,
    }

    // 模拟没有文件树接口的旧式来源，同版时只允许一次头部请求。
    struct IndexSource<'a> {
        header: &'a [u8],
        body: &'a [u8],
        reads: RefCell<Vec<Read>>,
    }

    impl<'a> IndexSource<'a> {
        fn new(header: &'a [u8], body: &'a [u8]) -> Self {
            Self { header, body, reads: RefCell::default() }
        }
    }

    impl Source for IndexSource<'_> {
        // 总索引门禁的来源只应看到总索引路径。
        fn read_header_3_lines(&self, path: &str) -> io::Result<Vec<u8>> {
            assert_eq!(path, INDEX);
            self.reads.borrow_mut().push(Read::Header);
            Ok(self.header.to_vec())
        }

        fn read_full_file(&self, path: &str) -> io::Result<Vec<u8>> {
            assert_eq!(path, INDEX);
            self.reads.borrow_mut().push(Read::Full);
            Ok(self.body.to_vec())
        }
    }

    #[test]
    fn legacy_source_fetches_full_index_only_when_version_increases() -> io::Result<()> {
        // 两位数字的用例证明比较使用整数，而不是版本文本的顺序。
        let cases = [(1, 2, Some(2)), (3, 2, None), (2, 2, None), (2, 10, Some(10))];
        for (local, remote, expected) in cases {
            let body = format!("version = {remote}\nfiles = []\n");
            let source = IndexSource::new(body.as_bytes(), body.as_bytes());
            let actual = fetch_index(&source, Legacy(local))?.map(|index| {
                assert_eq!(index.bytes, body.as_bytes());
                index.index.version
            });
            assert_eq!(actual, expected.map(Legacy));
            let reads = if expected.is_some() { &[Read::Header, Read::Full][..] } else { &[Read::Header] };
            assert_eq!(source.reads.borrow().as_slice(), reads);
        }
        Ok(())
    }

    #[test]
    fn release_era_supersedes_legacy_but_never_rolls_back() -> io::Result<()> {
        // 发行重置后只在跨世代向前移动时读取完整索引。
        let release = b"version = '1.0.0'\nfiles = []\n";
        let source = IndexSource::new(release, release);
        let reset = SemVer([1, 0, 0]);
        let upgraded = fetch_index(&source, Legacy(3))?.ok_or_else(|| invalid("点分索引应当取代历史索引"))?;
        assert_eq!(upgraded.index.version, reset);
        assert_eq!(*source.reads.borrow(), [Read::Header, Read::Full]);

        // 整数和较低点分版本的回退都应在文件头处停止。
        for (local, remote) in
            [(reset, b"version = 9223372036854775807\n".as_slice()), (SemVer([1, 10, 0]), b"version = '1.9.0'\n".as_slice())]
        {
            let source = IndexSource::new(remote, b"");
            assert!(fetch_index(&source, local)?.is_none());
            assert_eq!(*source.reads.borrow(), [Read::Header]);
        }
        Ok(())
    }

    #[test]
    fn rejects_malformed_probes_without_fetching_index() {
        // 不合法的版本、重复、超限、溢出及乱码都必须在获取正文前暴露。
        let too_long = vec![b'#'; HEADER_LIMIT + 1];
        let cases: &[&[u8]] = &[
            b"# first\n# second\n# third\n",
            b"version = 2\nversion = 3\n",
            br#"version = 2
"\u0076ersion" = 3"#,
            b"version = -1\n",
            b"version = \"2\"\n",
            b"version = \"1.00.0\"\n",
            b"version = 9223372036854775808\n",
            b"version = 2\n# \xff\n",
            &too_long,
        ];
        for header in cases {
            let source = IndexSource::new(header, b"version = 3\nfiles = []\n");
            // 尚未读取正文时，坏头部必须明确报告数据错误。
            let failure = fetch_index(&source, Legacy(1)).unwrap_err();
            assert_eq!(failure.kind(), io::ErrorKind::InvalidData);
            assert_eq!(*source.reads.borrow(), [Read::Header]);
        }
    }

    #[test]
    fn rejects_forbidden_paths_in_full_index() {
        // 版本匹配后仍须验证登记内容，账本路径不得流向子项更新。
        let body = b"version = 2\nfiles = [\"resource/package.toml\"]\n";
        let source = IndexSource::new(body, body);
        let failure = fetch_index(&source, Legacy(1)).unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_version_change_between_probe_and_body() {
        // 两次读取分别可解析，但不同版本不能组成同一候选索引。
        let source = IndexSource::new(b"version = 2\n", b"version = 3\nfiles = []\n");
        let failure = fetch_index(&source, Legacy(1)).unwrap_err();
        assert!(failure.to_string().contains("预检版本为 2"));
        assert_eq!(*source.reads.borrow(), [Read::Header, Read::Full]);
    }
}
