//! 目录查询只返回公开数据；安装前重新核对游戏与附件归属并复核安装任务。

use super::{
    gamebanana, invalid, local_mods,
    mod_sources::{self, Source, Sources},
    nexus,
    nxm::Grant,
};
use crate::server::{
    config::nexus_token,
    download::bounded_http_io,
    game_install::{archive::Volume, manifest::ArchiveFormat},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read, Write},
    num::NonZeroU64,
};

pub(crate) use super::mod_sources::Provider;

pub(super) type Progress<'a> = dyn FnMut(u64, Option<u64>) -> io::Result<()> + 'a;

const ATTACHMENT_BUFFER: usize = 64 * 1024;

// 把正文与匿名目标文件作为同一次传输借用，不接触发布目录。
pub(super) struct AttachmentIo<'a, R> {
    pub body: &'a mut R,
    pub file: &'a mut File,
}

// 渲染器不能指定目标路径或远端 HTTP 地址，只有游戏和固定操作进入宿主。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    game: String,
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Operation {
    Sources,
    SaveNexusToken { token: String },
    ClearNexusToken,
    Catalog { provider: Provider, query: String, page: u32 },
    Details { provider: Provider, item: u64 },
    Description { provider: Provider, item: NonZeroU64 },
}

// 安装落点绑定游戏任务；远端编号只用于选择附件和构造本地收据键。
pub(crate) struct Download<'a> {
    pub game: &'a str,
    pub task: i64,
    pub job_id: i64,
    pub provider: Provider,
    pub item: u64,
    pub file: u64,
    pub grant: Option<&'a str>,
}

impl Download<'_> {
    fn key(&self) -> String {
        // 两个站点可以有相同数字附件 ID，但不能覆盖对方的收据。
        format!("{}-{}-{}", self.provider.id(), self.item, self.file)
    }

    // 密钥只注入 Nexus 适配器，下载签名不进入日志或安装参数。
    fn download_nexus(
        &self,
        config: &nexus::Config,
        game: &str,
        progress: &mut Progress<'_>,
    ) -> io::Result<(String, (Volume, ArchiveFormat))> {
        let token = nexus_token::load()?.ok_or_else(|| invalid("请先配置 Nexus Mods API 密钥。"))?;
        let target = (game, self.item, self.file);
        // 网站许可只在本次请求内有效，不跟随受管收据写入磁盘。
        let grant = self.grant.map(|url| Grant::from_link(url, target)).transpose()?;
        nexus::download(nexus::DownloadRequest { config, target, token: &token, permit: grant.as_ref().map(Grant::permit) }, progress)
    }
}

// 接收上限为 IPC 协议预算预留余量，解析器不接受截断后的 JSON 尾部。
pub(super) fn run(input: impl Read, out: impl Write) -> io::Result<()> {
    // 解析失败不回显 JSON，因为请求可能包含密钥或网站签名。
    let request: Request = serde_json::from_reader(input.take(4097)).map_err(|_| invalid("无效的远程 Mod 请求。"))?;
    serde_json::to_writer(out, &request.into_response()?).map_err(io::Error::from)
}

impl Request {
    fn into_response(self) -> io::Result<Value> {
        let sites = mod_sources::for_game(&self.game)?;
        match self.operation {
            Operation::Sources => describe(sites),
            Operation::SaveNexusToken { token } => configure_nexus(Some(&token)),
            Operation::ClearNexusToken => configure_nexus(None),
            Operation::Catalog { provider, query, page } => catalog(sites.select(provider)?, &query, page),
            Operation::Details { provider, item } => details(sites.select(provider)?, item),
            Operation::Description { provider, item } => description(sites.select(provider)?, item.into()),
        }
    }
}

fn value<T: Serialize>(item: T) -> io::Result<Value> {
    serde_json::to_value(item).map_err(io::Error::from)
}

// 清单未登记站点时不会出现账号入口；IPC 不返回密钥明文。
fn describe(sites: Sources) -> io::Result<Value> {
    let mut providers = Vec::with_capacity(2);
    if sites.gamebanana.is_some() {
        providers.push(Provider::GameBanana);
    }
    let nexus = if sites.nexus.is_some() {
        providers.push(Provider::Nexus);
        Some(serde_json::json!({ "configured": nexus_token::load()?.is_some(), "accountUrl": sites.nexus_account_url }))
    } else {
        None
    };
    Ok(serde_json::json!({ "providers": providers, "websites": sites.websites, "available": sites.available, "nexus": nexus }))
}

// 本机密钥全局生效，不复制到游戏设置或资源清单。
fn configure_nexus(token: Option<&str>) -> io::Result<Value> {
    if let Some(token) = token {
        nexus_token::save(token)?;
        return Ok(Value::Bool(true));
    }
    nexus_token::clear()?;
    Ok(Value::Bool(false))
}

fn catalog(source: Source, query: &str, page: u32) -> io::Result<Value> {
    // 适配器可再收紧站点自身的页码范围，与 IPC 的输入预算并行。
    if query.len() > 256 || !(1..=10000).contains(&page) {
        return Err(invalid("无效的远程 Mod 搜索。"));
    }
    let query = query.trim();
    match source {
        Source::GameBanana(config, game) => value(gamebanana::catalog(&config, game, (query, page))?),
        Source::Nexus(config, game) => value(nexus::catalog(&config, (&game, query, page), nexus_token::load()?.as_deref())?),
    }
}

// 不从目录结果推断文件清单，附件状态以站点响应为准。
fn details(source: Source, item: u64) -> io::Result<Value> {
    match source {
        Source::GameBanana(config, game) => value(gamebanana::details(&config, game, item)?),
        Source::Nexus(config, game) => value(nexus::details(&config, (&game, item), nexus_token::load()?.as_deref())?),
    }
}

// 详情不进入目录或附件响应；没有可用截图时仍序列化为空数组。
#[derive(Serialize)]
pub(super) struct Description {
    pub description: String,
    pub images: Vec<super::CatalogImage>,
}

fn description(source: Source, item: u64) -> io::Result<Value> {
    let detail = match source {
        Source::GameBanana(config, game) => gamebanana::description(&config, game, item),
        Source::Nexus(config, game) => nexus::description(&config, (&game, item)),
    }?;
    value(detail)
}

// 保留作者的原始标记与换行；只有空白正文才让位于站点摘要。
pub(super) fn description_text(body: Option<String>, summary: Option<String>) -> String {
    body.into_iter().chain(summary).find(|text| !text.trim().is_empty()).unwrap_or_default()
}

/// 下载中心负责停止条件，以及在安装正式发布前提交不可取消的状态。
pub(crate) fn download(
    request: Download<'_>,
    mut progress: impl FnMut(u64, Option<u64>) -> io::Result<()>,
    begin_install: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    progress(0, None)?;
    let Download { game, task, job_id, provider, item, file, grant } = request;
    let sites = mod_sources::for_game(game)?;
    let (name, archive) = match sites.select(provider)? {
        Source::GameBanana(config, game) if grant.is_none() => gamebanana::download(&config, (game, item, file), &mut progress)?,
        Source::Nexus(config, game) => request.download_nexus(&config, &game, &mut progress)?,
        _ => return Err(invalid("GameBanana 下载不接受 Nexus Mods 许可。")),
    };
    // 传输不阻塞游戏；安装器取得启动共用的租约后才发布到 .Mod。
    progress(archive.0.length, Some(archive.0.length))?;
    let package = local_mods::ArchivePackage::downloaded((request.key(), name, job_id), archive);
    local_mods::install_archive((game, &task.to_string()), package, begin_install)
}

/// 恢复已进入发布阶段的任务；仅核对原安装代次的本地收据。
pub(crate) fn published(request: Download<'_>) -> io::Result<bool> {
    local_mods::archive_published((request.game, &request.task.to_string()), &request.key(), request.job_id)
}

impl<R: Read> AttachmentIo<'_, R> {
    pub(super) fn copy(self, (mut copied, size): (u64, u64), mut on_write: impl FnMut(u64, &[u8]) -> io::Result<()>) -> io::Result<()> {
        // 独立验证正文长度，最多多读一字节，不把超出声明的数据写入数据盘。
        let mut body = self.body.take(size - copied + 1);
        let mut block = [0; ATTACHMENT_BUFFER];
        loop {
            let n = bounded_http_io(|| body.read(&mut block)).map_err(attachment_io)?;
            if n == 0 {
                break;
            }
            copied += n as u64;
            if copied > size {
                return Err(wrong_length());
            }
            let chunk = &block[..n];
            self.file.write_all(chunk).map_err(attachment_io)?;
            // 回调不经过 HTTP 错误转换，必须原样保留暂停与取消信号。
            on_write(copied, chunk)?;
        }
        if copied != size {
            return Err(wrong_length());
        }
        Ok(())
    }
}

fn wrong_length() -> io::Error {
    invalid("Mod 附件长度与站点声明不符。")
}

pub(super) fn attachment_io(error: io::Error) -> io::Error {
    // 底层传输错误可能带签名查询，不向下载中心转交原始错误。
    io::Error::new(error.kind(), "无法读取或保存 Mod 附件。")
}

#[cfg(test)]
#[test]
fn rejects_old_synchronous_download_request() {
    let input = br#"{"game":"game","operation":{"kind":"download","provider":"gamebanana","task":"1","item":2,"file":3}}"#;
    assert!(serde_json::from_slice::<Request>(input).is_err());
}

#[cfg(test)]
#[test]
fn accepts_description_without_attachment_selection() -> serde_json::Result<()> {
    let input = br#"{"game":"game","operation":{"kind":"description","provider":"gamebanana","item":2}}"#;
    let request = serde_json::from_slice::<Request>(input)?;
    assert!(matches!(request.operation, Operation::Description { provider: Provider::GameBanana, item } if u64::from(item) == 2));
    let invalid_id = br#"{"game":"game","operation":{"kind":"description","provider":"gamebanana","item":0}}"#;
    assert!(serde_json::from_slice::<Request>(invalid_id).is_err());
    Ok(())
}

#[cfg(test)]
#[test]
fn stops_copying_on_progress_error() -> io::Result<()> {
    // 报告的是已经写到文件的字节，回调中止后不会读取剩余附件。
    let mut body = &[0; 2 * ATTACHMENT_BUFFER][..];
    let mut file = tempfile::tempfile()?;
    let error = AttachmentIo { body: &mut body, file: &mut file }
        .copy((0, 2 * ATTACHMENT_BUFFER as u64), |copied, chunk| {
            assert_eq!(copied, chunk.len() as u64);
            Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(error.to_string(), "cancelled");
    assert_eq!(file.metadata()?.len(), ATTACHMENT_BUFFER as u64);
    assert_eq!(body.len(), ATTACHMENT_BUFFER);
    Ok(())
}
