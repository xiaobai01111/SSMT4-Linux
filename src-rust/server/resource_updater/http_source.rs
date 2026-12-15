//! 来源配置给出提交查询和原始文件地址，同一次操作只读取一个不可变提交。

use super::{
    git_source::Source,
    invalid,
    manifest::{FULL_LIMIT, HEADER_LIMIT, INDEX, child_id},
    origins::Origin,
    requests::Endpoint,
};
use crate::server::http::{agent, read_body};
use std::io::{self, BufRead, BufReader, Read};
use ureq::Agent;

pub(super) struct HttpSource<'a> {
    // 配置快照在整个操作中保持有效，中途编辑的地址留到下一次检测。
    origin: &'a Origin,
    client: Agent,
    tree: std::cell::OnceCell<Tree>,
    trusted: std::cell::OnceCell<bool>,
    pub(super) commit: String,
}

impl<'a> HttpSource<'a> {
    pub(super) fn latest(origin: &'a Origin) -> io::Result<Self> {
        let client = agent();
        // JSON Pointer 可读取对象或数组，分支和平台的 API 结构由来源配置说明。
        let label = format!("查询 {} 的最新提交", origin.name);
        let sha = Endpoint::new(&client, &origin.commit_url, &label).field(&origin.commit_pointer)?;
        Self::pinned(origin, &sha)
    }

    pub(super) fn for_preview(origin: &'a Origin) -> io::Result<(Self, String)> {
        // 最新提交始终向来源验证。它的文件只使用本轮绑定到缓存键的客户端。
        let mut source = Self::latest(origin)?;
        let (client, identity) =
            crate::server::http::preview_client([&origin.commit_url, &origin.file_url, origin.tree_url.as_deref().unwrap_or("")])?;
        source.client = client;
        Ok((source, identity))
    }

    pub(super) fn pinned(origin: &'a Origin, sha: &str) -> io::Result<Self> {
        // 支持 SHA-1 和 SHA-256 对象，禁止用分支或路径替代用户确认的提交。
        if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("资源仓库提交号无效"));
        }
        Ok(Self {
            client: crate::server::http::resource_agent(),
            tree: std::cell::OnceCell::new(),
            trusted: std::cell::OnceCell::new(),
            origin,
            commit: sha.to_owned(),
        })
    }

    // 文件读取的诊断使用资源路径，URL 仅交给实际请求。
    fn url(&self, path: &str) -> io::Result<String> {
        // 可访问的路径与本地 Git 来源相同，账本和程序更新源均由各自的流程管理。
        if path != INDEX && !super::game::remote_path(path) {
            child_id(path)?;
        }
        self.verified_url(path)
    }

    fn verified_url(&self, path: &str) -> io::Result<String> {
        let expanded = self.origin.file_url.replace("{commit}", &self.commit).replace("{path}", path);
        Ok(crate::server::source_catalog::https(&expanded)?.to_string())
    }
}

#[derive(serde::Deserialize)]
struct Tree {
    tree: Vec<TreeEntry>,
    // 缺少完整性标志或上游明确截断时，必须停止本次发现。
    truncated: bool,
}

#[derive(serde::Deserialize)]
struct TreeEntry {
    #[serde(default)]
    sha: String,
    mode: String,
    path: String,
    #[serde(rename = "type")]
    kind: String,
}

impl HttpSource<'_> {
    fn tree(&self) -> io::Result<&Tree> {
        if let Some(tree) = self.tree.get() {
            return Ok(tree);
        }
        let tree = self.read_tree()?;
        Ok(self.tree.get_or_init(|| tree))
    }

    // 一次预览的普通来源与游戏共享 Git 树，网络结果只接受完整的固定提交树。
    fn read_tree(&self) -> io::Result<Tree> {
        // 省略 files 时通过固定提交枚举，已有显式列表的源无需树接口。
        let template = self
            .origin
            .tree_url
            .as_deref()
            .filter(|url| url.contains("{commit}"))
            .ok_or_else(|| invalid("自动发现子清单需要含 {commit} 的 tree_url"))?;
        let url = crate::server::source_catalog::https(&template.replace("{commit}", &self.commit))?;
        let label = format!("读取 {} 提交 {} 的文件树", self.origin.name, self.commit);
        let tree: Tree = Endpoint::new(&self.client, url.as_str(), &label).json(16 * FULL_LIMIT as u64)?;
        if tree.truncated {
            return Err(invalid("资源文件树被截断，无法完整检测"));
        }
        Ok(tree)
    }

    // 读取游戏图片时使用其交付单大小，普通清单仍沿用原有预算。
    fn whole_verified(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        self.body(&self.verified_url(path)?, path, limit)
    }

    fn whole(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        self.body(&self.url(path)?, path, limit)
    }

    fn body(&self, url: &str, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        let label = format!("读取 {} 的 {path}", self.commit);
        let endpoint = Endpoint::new(&self.client, url, &label);
        endpoint.receive(None, |response| {
            if response.status().as_u16() != 200 {
                return Err(invalid("资源未返回完整正文"));
            }
            read_body(response.body_mut(), limit as u64)
        })
    }
}

// 没有取得一棵完整 Git 树时，不能把暂时缺失的路径当作上游删除。
impl Tree {
    fn files(&self) -> impl Iterator<Item = &str> {
        self.tree.iter().filter(|entry| entry.regular()).map(|entry| entry.path.as_str())
    }

    fn runtime_file(&self, path: &str) -> io::Result<Option<String>> {
        // 递归树可能未展开子模块。已登记的父条目必须与本地读取一样是 Git 目录。
        for directory in super::runtime::parent_paths(path) {
            if let Some(entry) = self.entry(directory)?
                && (entry.kind != "tree" || entry.mode != "040000")
            {
                return Err(invalid(format!("Runtime 控制路径 {directory} 不是 Git 目录")));
            }
        }
        match self.entry(path)? {
            None => Ok(None),
            Some(entry) if entry.regular() => entry.object().map(Some),
            Some(_) => Err(invalid(format!("Runtime 文件 {path} 不是普通 Git 文件"))),
        }
    }

    fn entry(&self, path: &str) -> io::Result<Option<&TreeEntry>> {
        let mut entries = self.tree.iter().filter(|entry| entry.path == path);
        let entry = entries.next();
        if entries.next().is_some() {
            return Err(invalid(format!("资源文件树重复登记 {path}")));
        }
        Ok(entry)
    }
}

impl TreeEntry {
    // 只有参与运行声明更新的文件需要 Git 对象标识。普通清单仍兼容原有树格式。
    fn object(&self) -> io::Result<String> {
        if !matches!(self.sha.len(), 40 | 64) || !self.sha.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(invalid(format!("Runtime 缺少有效的 Git 文件标识 {}", self.path)));
        }
        Ok(self.sha.to_ascii_lowercase())
    }

    fn regular(&self) -> bool {
        self.kind == "blob" && matches!(self.mode.as_str(), "100644" | "100755")
    }
}

fn range_bytes(response: &mut ureq::http::Response<ureq::Body>) -> io::Result<Vec<u8>> {
    // 允许服务端忽略 Range；只在 206 响应中要求第一个字节确为零。
    let header = response.headers().get("content-range");
    let range = header.and_then(|v| v.to_str().ok());
    if response.status().as_u16() == 206 && !range.is_some_and(|v| v.starts_with("bytes 0-")) {
        return Err(invalid("资源的响应范围缺少文件开头"));
    }
    read_header(response.body_mut().as_reader())
}

impl HttpSource<'_> {
    // 来源和提交在本次操作中已固定，逐文件比较时复用随包来源核验结果。
    fn runtime_origin(&self) -> io::Result<bool> {
        if let Some(trusted) = self.trusted.get() {
            return Ok(*trusted);
        }
        let trusted = self.origin.full_restore() && super::runtime::authorized(self.origin)?;
        Ok(*self.trusted.get_or_init(|| trusted))
    }
}

impl Source for HttpSource<'_> {
    fn runtime_object(&self, path: &str) -> io::Result<Option<String>> {
        // 未获授权的镜像可以照常更新普通资源，不参与 Runtime 探测。
        if !self.runtime_origin()? {
            return Ok(None);
        }
        if !super::runtime::remote_path(path) {
            return Err(invalid("Runtime 数据路径无效"));
        }
        self.tree()?.runtime_file(path)
    }

    fn read_runtime(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        // 检测过的来源、文件路径和固定提交中的正常对象三者都须成立。
        if self.runtime_object(path)?.is_none() {
            return Err(invalid("Runtime 数据不是获授权提交中的普通文件"));
        }
        self.whole_verified(path, limit)
    }

    fn discover_files(&self) -> io::Result<Vec<String>> {
        Ok(super::manifest::discovered(self.tree()?.files()))
    }

    fn discover_games(&self) -> io::Result<Vec<String>> {
        // 旧来源若仅支持显式一级清单，不要求它提供游戏文件树。
        if self.origin.tree_url.is_none() {
            return Ok(Vec::new());
        }
        Ok(self.tree()?.files().filter_map(super::game::package_folder).collect())
    }

    // 所有下载路径还须确实是树中的普通 blob，跳过子模块和符号链接。
    fn read_game(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        if !super::game::remote_path(path) || !self.tree()?.files().any(|p| p == path) {
            return Err(invalid("游戏数据不是固定提交中的普通文件"));
        }
        self.whole(path, limit)
    }

    fn read_header_3_lines(&self, path: &str) -> io::Result<Vec<u8>> {
        // 多取一个字节用来识别超长文件头。上游忽略 Range 时也不会读完整清单。
        let url = self.url(path)?;
        let label = format!("探测 {} 的 {path}", self.commit);
        let range = format!("bytes=0-{HEADER_LIMIT}");
        Endpoint::new(&self.client, &url, &label).receive(Some(&range), range_bytes)
    }

    fn read_full_file(&self, path: &str) -> io::Result<Vec<u8>> {
        self.whole(path, FULL_LIMIT)
    }
}

// 三次读取共用一个预算，短文件的最后一行可以没有换行。
fn read_header(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut reader = BufReader::new(reader.take(HEADER_LIMIT as u64 + 1));
    let mut bytes = Vec::new();
    for _ in 0..3 {
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
    }
    if bytes.len() > HEADER_LIMIT {
        return Err(invalid("远程清单前三行超过 4096 字节"));
    }
    Ok(bytes)
}

// 复用随包总索引，在内存中提供固定提交的树，测试不依赖网络或特定仓库地址。
#[cfg(all(test, debug_assertions))]
#[test]
fn runtime_requires_the_shipped_origin_and_a_regular_tree_entry() -> io::Result<()> {
    let shipped = super::bundled_manifest(INDEX)?;
    let mut origin = super::origins::Origins::snapshot(&shipped)?
        .unwrap_or_default()
        .into_iter()
        .find(Origin::full_restore)
        .ok_or_else(|| invalid("测试分发包缺少支持整树恢复的来源"))?;
    let index = super::runtime::INDEX;
    let includes = |origin: &Origin, entries: Vec<TreeEntry>| -> io::Result<bool> {
        let source = HttpSource::pinned(origin, &"1".repeat(40))?;
        source.tree.get_or_init(|| Tree { tree: entries, truncated: false });
        Ok(source.runtime_object(index)?.is_some())
    };
    let file = |path: &str| TreeEntry { path: path.into(), mode: "100644".into(), kind: "blob".into(), sha: "1".repeat(40) };
    let complete = || vec![file(index)];
    assert!(includes(&origin, complete())?);
    // 没有入口时仍允许普通更新，入口存在就必须具备唯一可信的文件标识。
    assert!(!includes(&origin, vec![file(INDEX)])?);
    let link = TreeEntry { mode: "120000".into(), ..file(index) };
    assert!(includes(&origin, vec![link]).is_err());
    let false_tree = TreeEntry { mode: "120000".into(), kind: "tree".into(), ..file(super::runtime::ID) };
    assert!(includes(&origin, vec![false_tree]).is_err());
    assert!(includes(&origin, vec![file(index), file(index)]).is_err());
    assert!(includes(&origin, vec![TreeEntry { sha: String::new(), ..file(index) }]).is_err());
    // 同名来源更换下载模板后不再具有发布运行策略的权限。
    origin.file_url = "https://fixture.invalid/{commit}/{path}".into();
    assert!(!includes(&origin, complete())?);
    let mirror = HttpSource::pinned(&origin, &"1".repeat(40))?;
    assert!(mirror.read_runtime(index, FULL_LIMIT).is_err());
    Ok(())
}
