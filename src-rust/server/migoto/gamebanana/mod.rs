//! 只从 GameBanana 公开接口读取目录与附件；下载前重新核对附件与游戏归属。
//! 数据库不保存站点返回的临时地址，附件始终通过稳定编号重新取回。

mod description;
mod media;

use super::{
    CatalogImage, invalid,
    remote_mods::{AttachmentIo, Progress},
};
use crate::server::{
    download::{bounded_http_agent, bounded_http_io},
    filesystem::{UserDirs, descriptor},
    game_install::{archive, manifest::ArchiveFormat, transfer::decode},
    http,
    source_catalog::https,
};
use md5::{Digest, Md5};
use media::catalog_image;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    io::{self, Read},
    path::Path,
    time::Duration,
};
use ureq::{Agent, Body, http::Response};
use url::Url;

pub(super) use description::description;

// 可发布的来源配置只描述地址；请求字段和模型由 GameBanana API 协议决定。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    feed_url: String,
    search_url: String,
    details_url: String,
    website_url: String,
    file_url: String,
    download_hosts: Vec<String>,
}

impl Config {
    // 校验清单时同时确认编号位置与附件下载首跳，避免接纳无法使用的来源。
    pub(super) fn validate(&self) -> io::Result<()> {
        endpoint(&self.feed_url, "{game}", 1)?;
        https(&self.search_url)?;
        endpoint(&self.details_url, "{item}", 1)?;
        endpoint(&self.website_url, "{item}", 1)?;
        let file = endpoint(&self.file_url, "{file}", 1)?;
        if !self.allowed_host(&file) {
            return Err(invalid("GameBanana 附件地址不在已登记的主机列表。"));
        }
        Ok(())
    }

    // 与重定向复核共用主机匹配规则，信任不随跳数扩大。
    fn allowed_host(&self, url: &Url) -> bool {
        allowed_host(url, &self.download_hosts)
    }
}

fn endpoint(template: &str, marker: &str, id: u64) -> io::Result<Url> {
    // 只替换固定的数字编号；用户输入的搜索词单独以查询参数编码。
    if !template.contains(marker) {
        return Err(invalid("GameBanana 来源地址缺少编号占位符。"));
    }
    https(&template.replace(marker, &id.to_string()))
}

fn client(seconds: u64) -> Agent {
    bounded_http_agent(
        Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(seconds)))
            .build(),
    )
}
// 下载长度是压缩后的上限；解码器另行限制解包体积和成员数。
const MAX_PACKED: u64 = 1024 * 1024 * 1024;

#[derive(Deserialize)]
struct Named {
    #[serde(rename = "_sName")]
    name: String,
}

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(rename = "_idRow")]
    // 目录混合多个产品模型；能辨认编号并不代表可入下载队列。
    id: u64,
    #[serde(rename = "_sName")]
    name: String,
    #[serde(rename = "_sModelName")]
    kind: String,
    #[serde(rename = "_bHasFiles", default)]
    has_files: bool,
    #[serde(rename = "_aSubmitter")]
    author: Option<Named>,
    #[serde(rename = "_aRootCategory")]
    category: Option<Named>,
    // 单独解码可选媒体，不让错误的图片字段影响整页反序列化。
    #[serde(rename = "_aPreviewMedia", borrow)]
    media: Option<&'a RawValue>,
}
// 目录常常没有作者或分类；附件详情不依赖这些展示字段。

#[derive(Serialize)]
struct Item {
    id: u64,
    name: String,
    author: Option<String>,
    category: Option<String>,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<CatalogImage>,
}

// 站点单独报告是否还有下一页，客户端筛掉非 Mod 条目后不能用列表长度推断。
#[derive(Deserialize)]
struct Metadata {
    #[serde(rename = "_bIsComplete")]
    complete: bool,
}
#[derive(Deserialize)]
struct Feed<'a> {
    #[serde(rename = "_aMetadata")]
    meta: Metadata,
    #[serde(rename = "_aRecords", borrow)]
    records: Vec<Record<'a>>,
}
#[derive(Serialize)]
pub(super) struct CatalogPage {
    items: Vec<Item>,
    more: bool,
}

// 列表与附件详情共用响应体积限制，各自按对应协议反序列化。
fn json_body(url: &Url) -> io::Result<Vec<u8>> {
    // 公开来源不用携带 GitHub 或其他站点的用户凭据。
    let mut response = bounded_http_io(|| client(20).get(url.as_str()).call()).map_err(ureq::Error::into_io)?;
    if response.status().as_u16() != 200 {
        return Err(invalid("GameBanana 未返回完整目录。"));
    }
    bounded_http_io(|| http::read_body(response.body_mut(), 4 * 1024 * 1024))
}

// 目录与搜索走不同 URL，但都校验为同一个只读结果形状。
pub(super) fn catalog(config: &Config, game: u64, search: (&str, u32)) -> io::Result<CatalogPage> {
    let url = catalog_url(config, game, search)?;
    catalog_page(&json_body(&url)?, config)
}

fn catalog_page(body: &[u8], config: &Config) -> io::Result<CatalogPage> {
    let feed: Feed<'_> = serde_json::from_slice(body)?;
    // Feed 混有评测、工具等模型；仅显示有附件的 Mod。
    let items =
        feed.records.into_iter().filter(|row| row.kind == "Mod" && row.has_files).map(|row| row.item(config)).collect::<io::Result<_>>()?;
    Ok(CatalogPage { items, more: !feed.meta.complete })
}

// 查询词及页码必须作为查询参数编码，不能选择路由或主机。
fn catalog_url(config: &Config, game: u64, (query, page): (&str, u32)) -> io::Result<Url> {
    let mut url = if query.is_empty() {
        let mut url = endpoint(&config.feed_url, "{game}", game)?;
        url.query_pairs_mut().append_pair("_sSort", "default");
        url
    } else {
        // 全站搜索不会隐式限制游戏与模型，必须传入两个过滤条件。
        let mut url = https(&config.search_url)?;
        url.query_pairs_mut()
            .append_pair("_sSearchString", query)
            .append_pair("_sModelName", "Mod")
            .append_pair("_idGameRow", &game.to_string());
        url
    };
    url.query_pairs_mut().append_pair("_nPage", &page.to_string());
    Ok(url)
}

impl Record<'_> {
    fn item(self, config: &Config) -> io::Result<Item> {
        let url = endpoint(&config.website_url, "{item}", self.id)?;
        // 以来源清单中的条目网页为同站校验基准，不信任图片自报的站点。
        let image = catalog_image(self.media, &url);
        Ok(Item {
            id: self.id,
            name: self.name,
            author: self.author.map(|author| author.name),
            category: self.category.map(|category| category.name),
            url: url.into(),
            image,
        })
    }
}
#[derive(Deserialize)]
struct Id {
    #[serde(rename = "_idRow")]
    id: u64,
}

// 界面只拿到名称、长度和编号；摘要不离开宿主。
#[derive(Deserialize, Serialize)]
pub(super) struct Attachment {
    #[serde(rename(deserialize = "_idRow"))]
    pub id: u64,
    #[serde(rename(deserialize = "_sFile"))]
    name: String,
    #[serde(rename(deserialize = "_nFilesize"))]
    size: u64,
    #[serde(rename(deserialize = "_bIsArchived"), default, skip_serializing)]
    archived: bool,
    #[serde(rename(deserialize = "_sMd5Checksum"), skip_serializing)]
    md5: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Details {
    #[serde(rename(deserialize = "_sName"))]
    pub name: String,
    #[serde(rename(deserialize = "_aGame"), skip_serializing)]
    game: Id,
    #[serde(rename(deserialize = "_aFiles"))]
    pub files: Vec<Attachment>,
}

pub(super) fn details(config: &Config, game: u64, item: u64) -> io::Result<Details> {
    // 目录不是授权凭据；下载前重新读取归属和附件状态。
    let mut url = endpoint(&config.details_url, "{item}", item)?;
    url.query_pairs_mut().append_pair("_csvProperties", "_sName,_aGame,_aFiles");
    let mut result: Details = serde_json::from_slice(&json_body(&url)?)?;
    if result.game.id != game {
        return Err(invalid("GameBanana 条目不属于此游戏。"));
    }
    // 归档或不支持的附件不能从详情结果生成可提交的下载命令。
    result.files.retain(Attachment::supported);
    Ok(result)
}

// 下载时重新确认附件未归档、属于当前游戏，且格式受本地解码器支持。
pub(super) fn download(
    config: &Config,
    (game, item, file): (u64, u64, u64),
    progress: &mut Progress<'_>,
) -> io::Result<(String, (archive::Volume, ArchiveFormat))> {
    let details = details(config, game, item)?;
    let attachment =
        details.files.into_iter().find(|entry| entry.id == file).ok_or_else(|| invalid("GameBanana 附件已变化或不支持下载。"))?;
    Ok((details.name, attachment.download(config, progress)?))
}

pub(super) fn archive_format(path: &str) -> Option<ArchiveFormat> {
    // 名称只用于选择解包器，归档成员与实际尺寸在解包层继续校验。
    let ext = Path::new(path).extension()?;
    if ext.eq_ignore_ascii_case("zip") {
        return Some(ArchiveFormat::Zip);
    }
    if ext.eq_ignore_ascii_case("7z") {
        return Some(ArchiveFormat::SevenZip);
    }
    ext.eq_ignore_ascii_case("rar").then_some(ArchiveFormat::Rar5)
}

impl Attachment {
    fn supported(&self) -> bool {
        !self.archived && (1..=MAX_PACKED).contains(&self.size) && archive_format(&self.name).is_some()
    }

    fn download(self, config: &Config, progress: &mut Progress<'_>) -> io::Result<(archive::Volume, ArchiveFormat)> {
        let format = archive_format(&self.name).ok_or_else(|| invalid("不支持此 Mod 压缩格式。"))?;
        // 正文落在活动数据盘的匿名暂存文件；失败不留下可见 Mod。
        let data = UserDirs::current()?.open_data_dir()?;
        let mut file = tempfile::tempfile_in(descriptor(&data))?;
        let mut response = download_response(config, self.id, || progress(0, Some(self.size)))?;
        // 等待 CDN 响应头时也可能收到取消；先复查，再阻塞读取正文。
        progress(0, Some(self.size))?;
        let stream = AttachmentIo { body: &mut response.body_mut().as_reader(), file: &mut file };
        read_attachment(stream, (self.size, self.md5.as_deref()), progress)?;
        Ok((archive::Volume { file, length: self.size, name: self.name }, format))
    }
}

// 只有站点提供摘要才计算 MD5；长度始终由正文独立验证。
fn read_attachment(
    stream: AttachmentIo<'_, impl Read>,
    (size, checksum): (u64, Option<&str>),
    progress: &mut Progress<'_>,
) -> io::Result<()> {
    let checksum = checksum.map(decode::<16>).transpose()?;
    // 字节流先受总长度约束；供应方有摘要时同一次遍历顺便核对。
    let mut hash = Md5::new();
    stream.copy((0, size), |copied, chunk| {
        if checksum.is_some() {
            hash.update(chunk);
        }
        progress(copied, Some(size))
    })?;
    if checksum.is_some_and(|expected| expected != <[u8; 16]>::from(hash.finalize())) {
        return Err(invalid("Mod 附件 MD5 校验失败。"));
    }
    Ok(())
}

// 不把上游 CDN 重定向交给 HTTP 库自动执行：每一跳都受活动清单限制。
fn download_response(config: &Config, id: u64, mut checkpoint: impl FnMut() -> io::Result<()>) -> io::Result<Response<Body>> {
    let client = client(300);
    let mut url = endpoint(&config.file_url, "{file}", id)?;
    if !config.allowed_host(&url) {
        return Err(invalid("附件主机未登记。"));
    }
    // 允许官方 CDN，拒绝任意跳转或非完整响应；页面没有传入下载 URL 的权限。
    for _ in 0..4 {
        checkpoint()?;
        let response = bounded_http_io(|| client.get(url.as_str()).call()).map_err(attachment_transport)?;
        let status = response.status();
        match status.as_u16() {
            200 => return Ok(response),
            301 | 302 | 303 | 307 | 308 => url = redirect(config, &url, &response)?,
            _ => return Err(invalid(format!("GameBanana 附件响应不是完整正文（HTTP {status}）。"))),
        }
    }
    Err(invalid("GameBanana 未返回可下载的完整附件。"))
}

fn attachment_transport(error: ureq::Error) -> io::Error {
    // CDN 跳转可能包含临时签名，历史记录只保留底层错误类别。
    io::Error::new(error.into_io().kind(), "无法连接 GameBanana 附件服务器。")
}

fn redirect(config: &Config, base: &Url, response: &Response<Body>) -> io::Result<Url> {
    // Location 可相对当前节点；解析后仍须检查完整主机，而不是匹配 URL 子串。
    let rejected = || invalid("GameBanana 附件跳转地址不在已登记的 CDN。");
    let header = response.headers().get("location").ok_or_else(rejected)?;
    let location = header.to_str().map_err(|_| rejected())?;
    let next = base.join(location).map_err(|_| rejected())?;
    if !config.allowed_host(&next) {
        return Err(rejected());
    }
    Ok(next)
}

fn allowed_host(url: &Url, hosts: &[String]) -> bool {
    // 数字占位覆盖按地域分配的 CDN 节点，其他主机地址必须完整相等。
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| hosts.iter().any(|pattern| host_matches(host, pattern)))
}

fn host_matches(host: &str, pattern: &str) -> bool {
    let Some((prefix, suffix)) = pattern.split_once("{number}") else {
        // 无占位符时仅接受主机完全相等，不接受后缀碰撞。
        return host == pattern;
    };
    host.strip_prefix(prefix)
        .and_then(|host| host.strip_suffix(suffix))
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_complete_body_and_vendor_md5() -> io::Result<()> {
        let mut file = tempfile::tempfile()?;
        let mut body = &b"abc"[..];
        // 大写摘要应当接受；正文不满三字节必须拒绝。
        let checksum = Some("900150983CD24FB0D6963F7D28E17F72");
        let mut updates = Vec::new();
        read_attachment(AttachmentIo { body: &mut body, file: &mut file }, (3, checksum), &mut |done, total| {
            updates.push((done, total));
            Ok(())
        })?;
        assert_eq!(updates, [(3, Some(3))]);
        let mut short = &b"ab"[..];
        assert!(read_attachment(AttachmentIo { body: &mut short, file: &mut file }, (3, checksum), &mut |_, _| Ok(())).is_err());
        let mut wrong = &b"abd"[..];
        assert!(read_attachment(AttachmentIo { body: &mut wrong, file: &mut file }, (3, checksum), &mut |_, _| Ok(())).is_err());
        Ok(())
    }

    #[test]
    fn follows_numbered_gamebanana_cdn_but_not_unrelated_hosts() -> anyhow::Result<()> {
        // 一级 CDN 只重定向到编号节点，不能放行任意带 GameBanana 字样的主机。
        let cdn = Url::parse("https://filecache38.gamebanana.com/mods/sample.zip")?;
        let unrelated = Url::parse("https://filecache38.gamebanana.com.example.org/mods/sample.zip")?;
        let hosts = ["filecache{number}.gamebanana.com".into()];
        assert!(allowed_host(&cdn, &hosts));
        assert!(!allowed_host(&unrelated, &hosts));
        Ok(())
    }
}
