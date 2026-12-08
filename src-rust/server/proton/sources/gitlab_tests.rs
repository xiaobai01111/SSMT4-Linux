//! 自建 GitLab 的主机和路径不参与协议识别，所有查询沿用清单声明的根地址。

use super::{Config, Sources, remote::Reply};
use serde_json::{json, to_vec};
use std::io;
use ureq::http::{HeaderMap, HeaderValue};
use url::Url;

// 使用不同于官方地址的路径前缀，确保不会靠主机或路径猜测提供方。
const MANIFEST: &[u8] = br#"version = "1.1.0"
[api]
gitlab_releases = "https://gitlab.example.test/instance/projects/"
[[sources]]
id = "custom"
provider = "gitlab_releases"
repo = "Owner/Project"
limit = 2
assets.x86_64 = ["dxvk% build-{version}.tar.gz"]
"#;
const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
// 文件名含空格与百分号，验证路径只编码一层。
const FILE_API: &str = "https://gitlab.example.test/instance/projects/Owner%2FProject/repository/files/releases%2Fdxvk%25%20build-2.tar.gz";

#[test]
fn custom_gitlab_uses_configured_release_and_file_endpoints() -> io::Result<()> {
    let sources = Sources::new(Config::load(MANIFEST)?, "x86_64", &release_page);
    let families = sources.list(&Default::default())?;
    let versions = &families[0].versions;
    assert_eq!(versions.iter().map(|v| v.version.as_str()).collect::<Vec<_>>(), ["v3", "v2"]);
    // 安装旧页的版本必须再次按数字 ID 找到同一个发布，再读取其文件元数据。
    let release = sources.resolve(&versions[1].id, |url| {
        // 仓库路径和文件路径都不能把内部斜杠当成新的 URL 分量。
        assert_eq!(url.as_str(), format!("{FILE_API}?ref=HEAD"));
        let mut headers = HeaderMap::new();
        headers.insert("x-gitlab-content-sha256", HeaderValue::from_static(DIGEST));
        headers.insert("x-gitlab-size", HeaderValue::from_static("4321"));
        headers.insert("x-gitlab-commit-id", HeaderValue::from_static(COMMIT));
        Ok(headers)
    })?;
    assert_eq!(release.info.size, 4321);
    assert_eq!(serde_json::to_value(release.checksum)?, DIGEST);
    // 安装地址使用元数据返回的提交，而不是查询摘要时使用的可变 HEAD。
    assert_eq!(release.url, format!("{FILE_API}/raw?ref={COMMIT}"));
    Ok(())
}

fn release_page(url: &Url, _: u64) -> io::Result<Reply> {
    assert_eq!(url.host_str(), Some("gitlab.example.test"));
    assert_eq!(url.path(), "/instance/projects/Owner%2FProject/releases");
    let (version, last_page) = match url.query() {
        Some("per_page=2&page=1") => (3, false),
        Some("per_page=2&page=2") => (2, true),
        _ => panic!("非预期的分页请求 {url}"),
    };
    // 发布链接只用于展示；安装读取仓库元数据，不能改为下载未冻结的链接。
    let rows = json!([{"tag_name": format!("v{version}"), "released_at": "2026-01-10", "assets": {
        "links": [{"id": 42, "name": format!("dxvk% build-{version}.tar.gz"), "url": "https://assets.example.test/build.tar.gz"}]
    }}]);
    Ok(Reply { body: to_vec(&rows)?, last_page })
}
