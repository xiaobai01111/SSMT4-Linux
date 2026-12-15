//! 清单给出 API 根地址，提供方决定仓库路径编码、分页参数和响应协议。

use super::remote::https_url;
use regex::Regex;
use std::{borrow::Cow, io, sync::LazyLock};
use url::Url;

static REPOSITORY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9_-]+/[A-Za-z0-9_-][A-Za-z0-9_.-]*\z").expect("仓库名正则"));
static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[a-zA-Z0-9.-]+\z").expect("Forgejo 主机名正则"));

// 按清单标记选择协议；自建服务的域名与前缀不参与识别。
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) enum Provider {
    Github,
    Forgejo,
    Gitlab,
}

impl TryFrom<&str> for Provider {
    type Error = io::Error;

    fn try_from(name: &str) -> io::Result<Self> {
        match name {
            "github_releases" => Ok(Self::Github),
            "forgejo_releases" => Ok(Self::Forgejo),
            "gitlab_releases" => Ok(Self::Gitlab),
            _ => Err(io::Error::other("来源提供方无效")),
        }
    }
}

impl Provider {
    pub fn base_url(self, base: &str, host: Option<&str>) -> io::Result<Url> {
        let base = match self {
            Self::Forgejo => forgejo_base(base, host)?,
            _ => Cow::Borrowed(base),
        };
        parse_base(&base)
    }
}

// GitLab 的发布和文件 API 都从项目路径派生，不能根据一个发行地址反推另一个。
pub(super) struct Project {
    pub provider: Provider,
    pub url: Url,
}

// 上游地址与协议都相同时，多个组件变体才能共享同一份分页结果。
#[derive(Eq, Hash, PartialEq)]
pub(super) struct Listing {
    pub provider: Provider,
    pub url: Url,
}

impl Project {
    pub fn validate_repo(repo: &str) -> io::Result<()> {
        REPOSITORY.is_match(repo).then_some(()).ok_or_else(|| io::Error::other("仓库名无效"))
    }

    pub fn new(provider: Provider, mut url: Url, repo: &str) -> io::Result<Self> {
        Self::validate_repo(repo)?;
        // GitLab 使用单个编码过的项目分量，GitHub/Forgejo 使用分开的 owner/repo。
        let mut path = url.path_segments_mut().map_err(|()| invalid_base())?;
        // 根地址可以带末尾斜杠，不在仓库前生成额外的空分量。
        path.pop_if_empty();
        match provider {
            Provider::Gitlab => path.push(repo),
            _ => path.extend(repo.split('/')),
        };
        drop(path);
        Ok(Self { provider, url })
    }

    pub fn release_url(mut self, id: Option<&str>) -> io::Result<Url> {
        // 详情 ID 在进入协议层前已经过十进制校验。
        self.url.path_segments_mut().map_err(|()| invalid_base())?.extend(std::iter::once("releases").chain(id));
        Ok(self.url)
    }

    pub fn listing(self, limit: i64) -> io::Result<Listing> {
        // Forgejo 的页长参数与 GitHub/GitLab 不同，页码由分页器逐次添加。
        let provider = self.provider;
        let key = if provider == Provider::Forgejo { "limit" } else { "per_page" };
        let mut url = self.release_url(None)?;
        url.query_pairs_mut().append_pair(key, &limit.to_string());
        Ok(Listing { provider, url })
    }
}

fn forgejo_base<'a>(base: &'a str, host: Option<&str>) -> io::Result<Cow<'a, str>> {
    // 先验证主机名，再替换占位符，配置中的 host 不能改变 URL 结构。
    let host = host.filter(|host| HOST.is_match(host)).ok_or_else(|| io::Error::other("Forgejo 主机名无效"))?;
    // 明确的绝对地址也可用于自建镜像或反向代理。
    if !base.contains("{host}") {
        return Ok(Cow::Borrowed(base));
    }
    // 主机占位符只能完整占据主机部分，路径中的重复占位符留给 parse_base 拒绝。
    if base.split('/').nth(2) != Some("{host}") {
        return Err(invalid_base());
    }
    Ok(Cow::Owned(base.replacen("{host}", host, 1)))
}

fn parse_base(base: &str) -> io::Result<Url> {
    // 根地址不能包含未展开的占位符、歧义分隔符或与分页冲突的查询参数。
    if base.contains(['{', '}', '\\', '%']) || base.split('/').any(|part| matches!(part, "." | "..")) || base.contains(char::is_whitespace)
    {
        return Err(invalid_base());
    }
    let url = https_url(base)?;
    let has_suffix = url.query().is_some() || url.fragment().is_some();
    if has_suffix {
        return Err(invalid_base());
    }
    Ok(url)
}

fn invalid_base() -> io::Error {
    io::Error::other("来源 API 根地址无效")
}
