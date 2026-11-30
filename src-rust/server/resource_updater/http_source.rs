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
    tree: std::cell::OnceCell<Vec<String>>,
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
        Ok(Self { client: crate::server::http::resource_agent(), tree: std::cell::OnceCell::new(), origin, commit: sha.to_owned() })
    }

    // 文件读取的诊断使用资源路径，URL 仅交给实际请求。
    fn url(&self, path: &str) -> io::Result<String> {
        // 可访问的路径与本地 Git 来源相同，账本和程序更新源均由各自的流程管理。
        if path != INDEX && !super::game::remote_path(path) {
            child_id(path)?;
        }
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
    mode: String,
    path: String,
    #[serde(rename = "type")]
    kind: String,
}

impl HttpSource<'_> {
    fn paths(&self) -> io::Result<&[String]> {
        if let Some(paths) = self.tree.get() {
            return Ok(paths);
        }
        let paths = self.read_tree()?;
        Ok(self.tree.get_or_init(|| paths))
    }

    // 一次预览的普通来源与游戏共享 Git 树，网络结果只接受完整的固定提交树。
    fn read_tree(&self) -> io::Result<Vec<String>> {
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
        tree.paths()
    }

    // 读取游戏图片时使用其交付单大小，普通清单仍沿用原有预算。
    fn whole(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        let url = self.url(path)?;
        let label = format!("读取 {} 的 {path}", self.commit);
        let endpoint = Endpoint::new(&self.client, &url, &label);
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
    fn paths(self) -> io::Result<Vec<String>> {
        // 被截断的树不能作为完整快照，模式和类型同时约束可取回的文件。
        if self.truncated {
            return Err(invalid("资源文件树被截断，无法完整检测"));
        }
        let files = self.tree.into_iter().filter(|e| e.kind == "blob" && matches!(e.mode.as_str(), "100644" | "100755"));
        Ok(files.map(|e| e.path).collect())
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

impl Source for HttpSource<'_> {
    fn supports_discovery(&self) -> bool {
        self.origin.tree_url.is_some()
    }

    fn discover_files(&self) -> io::Result<Vec<String>> {
        Ok(super::manifest::discovered(self.paths()?.iter().map(String::as_str)))
    }

    fn discover_games(&self) -> io::Result<Vec<String>> {
        // 旧来源若仅支持显式一级清单，不要求它提供游戏文件树。
        if !self.supports_discovery() {
            return Ok(Vec::new());
        }
        Ok(self.paths()?.iter().filter_map(|p| super::game::package_folder(p)).collect())
    }

    // 所有下载路径还须确实是树中的普通 blob，跳过子模块和符号链接。
    fn read_game(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        if !super::game::remote_path(path) || !self.paths()?.iter().any(|p| p == path) {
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
