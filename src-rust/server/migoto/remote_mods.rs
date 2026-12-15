//! 目录查询只返回公开数据；安装前重新核对游戏与附件归属并复核安装任务。

use super::{
    gamebanana, invalid, local_mods,
    mod_sources::{self, Api, RemoteSource, Sources},
    nexus,
    nxm::Grant,
};
use crate::server::{config::remote_token, download::bounded_http_io};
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
    Sources {},
    SaveCredential { provider: Provider, token: String },
    ClearCredential { provider: Provider },
    Catalog { provider: Provider, query: String, page: u32 },
    Details { provider: Provider, item: NonZeroU64 },
    Description { provider: Provider, item: NonZeroU64 },
}

impl Operation {
    // 来源映射和查询都可能打开配置文件，先核实无需访问磁盘的参数。
    fn valid(&self) -> bool {
        match self {
            // 窗口编号为 JS 数字，禁止相邻编号在传输时合并。
            Self::Details { item, .. } | Self::Description { item, .. } => item.get() <= 9_007_199_254_740_991,
            Self::Catalog { query, page, .. } => query.len() <= 256 && (1..=10000).contains(page),
            Self::SaveCredential { token, .. } => remote_token::valid(token),
            Self::Sources {} | Self::ClearCredential { .. } => true,
        }
    }
}

// 安装落点绑定游戏任务；远端编号只用于选择附件和构造本地收据键。
pub(crate) struct Download<'a> {
    pub game: &'a str,
    pub task: i64,
    pub workspace: local_mods::ModWorkspace,
    pub job_id: i64,
    pub provider: &'a Provider,
    pub item: u64,
    pub file: u64,
    pub grant: Option<&'a str>,
}

impl Download<'_> {
    fn key(&self) -> String {
        // 两个站点可以有相同数字附件 ID，但不能覆盖对方的收据。
        format!("{}-{}-{}", self.provider.id(), self.item, self.file)
    }
}

// 账号和许可的能力来自已选来源，不能从另一个来源借用。
fn token(source: &RemoteSource) -> io::Result<Option<String>> {
    source.account().map(|account| account.credential_key.load()).transpose().map(Option::flatten)
}

pub(crate) fn valid_grant_field(grant: &str) -> bool {
    !grant.trim().is_empty() && grant.len() <= 2048 && !grant.chars().any(char::is_control)
}

// 不允许用另一个来源配置的许可方案解释此链接。
fn permission(source: &RemoteSource, (item, file): (u64, u64), grant: Option<&str>) -> io::Result<Option<Grant>> {
    let Some(grant) = grant else { return Ok(None) };
    let (Api::Nexus(_, domain), Some(scheme)) = (source.api()?, source.grant_scheme()) else {
        return Err(invalid("活动资源未为所选 Mod 来源登记下载许可。"));
    };
    if !valid_grant_field(grant) {
        return Err(invalid("Mod 下载许可格式无效。"));
    }
    Grant::from_link(grant, scheme, (domain, item, file)).map(Some)
}

// 入队前核对能力和绑定关系，但不读取凭据或连接附件站点。
// 许可随本次任务使用，错误内容不回显链接或签名。
pub(crate) fn authorize_download((game, provider): (&str, &Provider), target: (u64, u64), grant: Option<&str>) -> io::Result<()> {
    let sources = mod_sources::for_game(game)?;
    let source = sources.select(provider)?;
    permission(source, target, grant).map(drop)
}

// 接收上限为 IPC 协议预算预留余量，解析器不接受截断后的 JSON 尾部。
pub(super) fn run(input: impl Read, out: impl Write) -> io::Result<()> {
    let request = Request::read(input)?;
    serde_json::to_writer(out, &request.into_response()?).map_err(io::Error::from)
}

impl Request {
    fn read(input: impl Read) -> io::Result<Self> {
        // 解析失败不回显 JSON，因为请求可能包含密钥或网站签名。
        // 额外读取一字节可区分恰好达到上限和被截断的请求。
        let mut bytes = Vec::new();
        input.take(4097).read_to_end(&mut bytes)?;
        let request: Self = serde_json::from_slice(&bytes).map_err(|_| invalid("无效的远程 Mod 请求。"))?;
        if bytes.len() > 4096 || !crate::server::game_install::manifest::valid_id(&request.game) || !request.operation.valid() {
            return Err(invalid("无效的远程 Mod 请求。"));
        }
        Ok(request)
    }

    fn into_response(self) -> io::Result<Value> {
        let sites = mod_sources::for_game(&self.game)?;
        match self.operation {
            Operation::Sources {} => describe(sites),
            Operation::SaveCredential { provider, token } => configure(sites.select(&provider)?, Some(&token)),
            Operation::ClearCredential { provider } => configure(sites.select(&provider)?, None),
            Operation::Catalog { provider, query, page } => catalog(sites.select(&provider)?, &query, page),
            Operation::Details { provider, item } => details(sites.select(&provider)?, item.into()),
            Operation::Description { provider, item } => description(sites.select(&provider)?, item.into()),
        }
    }
}

fn value<T: Serialize>(item: T) -> io::Result<Value> {
    serde_json::to_value(item).map_err(io::Error::from)
}

// 清单未登记账号时不展示入口；只返回已配置状态和导航地址。
fn describe(sites: Sources) -> io::Result<Value> {
    let providers = sites.providers.iter().map(summary).collect::<io::Result<Vec<_>>>()?;
    Ok(serde_json::json!({ "providers": providers, "websites": sites.websites, "available": sites.available }))
}

fn summary(source: &RemoteSource) -> io::Result<Value> {
    let account = source
        .account()
        .map(|account| -> io::Result<_> {
            Ok(serde_json::json!({ "configured": account.credential_key.load()?.is_some(), "url": account.url }))
        })
        .transpose()?;
    Ok(serde_json::json!({ "id": source.id(), "name": source.name(), "account": account, "grantScheme": source.grant_scheme() }))
}

fn configure(source: &RemoteSource, token: Option<&str>) -> io::Result<Value> {
    let account = source.account().ok_or_else(|| invalid("活动资源未为所选 Mod 来源登记账号。"))?;
    if let Some(token) = token {
        account.credential_key.save(token)?;
    } else {
        account.credential_key.clear()?;
    }
    Ok(Value::Bool(token.is_some()))
}

fn catalog(source: &RemoteSource, query: &str, page: u32) -> io::Result<Value> {
    let query = query.trim();
    match source.api()? {
        Api::GameBanana(config, game) => value(gamebanana::catalog(config, game, (query, page))?),
        Api::Nexus(config, game) => value(nexus::catalog(config, (game, query, page), token(source)?.as_deref())?),
    }
}

#[cfg(test)]
#[test]
fn remote_protocol_rejects_malformed_identifiers_and_fields() {
    use serde_json::json;
    // 校验在来源查询、联网、凭据修改之前完成。错误不得回显敏感字段。
    for op in [
        json!({"kind":"catalog","provider":"nexus","query":"界".repeat(86),"page":2}),
        json!({"kind":"catalog","provider":"nexus","query":"纹理","page":10001}),
        json!({"kind":"catalog","provider":"bad/id","query":"纹理","page":2}),
        json!({"kind":"details","provider":"nexus","item":0}),
        json!({"kind":"description","provider":"nexus","item":9007199254740992_u64}),
        json!({"kind":"sources","provider":"nexus"}),
        json!({"kind":"clear-credential","provider":"nexus","token":"no"}),
        json!({"kind":"save-credential","provider":"nexus","token":"non ascii 空格"}),
    ] {
        let bytes = json!({"game":"demo","operation":op}).to_string();
        let error = Request::read(bytes.as_bytes()).err().expect("应拒绝无效请求");
        assert_eq!(error.to_string(), "无效的远程 Mod 请求。");
    }
}

// 不从目录结果推断文件清单，附件状态以站点响应为准。
fn details(source: &RemoteSource, item: u64) -> io::Result<Value> {
    match source.api()? {
        Api::GameBanana(config, game) => value(gamebanana::details(config, game, item)?),
        Api::Nexus(config, game) => value(nexus::details(config, (game, item), token(source)?.as_deref())?),
    }
}

// 详情不进入目录或附件响应；没有可用截图时仍序列化为空数组。
#[derive(Serialize)]
pub(super) struct Description {
    pub description: String,
    pub images: Vec<super::CatalogImage>,
}

fn description(source: &RemoteSource, item: u64) -> io::Result<Value> {
    let detail = match source.api()? {
        Api::GameBanana(config, game) => gamebanana::description(config, game, item),
        Api::Nexus(config, game) => nexus::description(config, (game, item)),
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
    let Download { game, task, workspace, job_id, provider, item, file, grant } = request;
    let sites = mod_sources::for_game(game)?;
    let source = sites.select(provider)?;
    let api = source.api()?;
    // 资源可能已更新，执行前重新核对活动来源、附件授权和期限。
    let permit = permission(source, (item, file), grant)?;
    let (name, archive) = match api {
        Api::GameBanana(config, game) => gamebanana::download(config, (game, item, file), &mut progress)?,
        Api::Nexus(config, game) => {
            let token = token(source)?.ok_or_else(|| invalid("请先配置所选 Mod 来源的 API 密钥。"))?;
            let target = (game, item, file);
            let permit = permit.as_ref().map(Grant::permit);
            nexus::download(nexus::DownloadRequest { config, target, token: &token, permit }, &mut progress)?
        }
    };
    // 传输不阻塞游戏；安装器取得启动共用的租约后才发布到所选工作区的 Mods/.Mods。
    progress(archive.0.length, Some(archive.0.length))?;
    let package = local_mods::ArchivePackage::downloaded((request.key(), name, job_id), archive);
    local_mods::install_archive((game, &task.to_string(), workspace), package, begin_install)
}

/// 恢复已进入发布阶段的任务；仅核对原安装代次的本地收据。
pub(crate) fn published(request: Download<'_>) -> io::Result<bool> {
    // 同一附件可装入两种模式。恢复使用入队时的工作区，不读取管理页当前的选择。
    let task = request.task.to_string();
    local_mods::archive_published((request.game, &task, request.workspace), &request.key(), request.job_id)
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
    assert!(
        matches!(request.operation, Operation::Description { provider, item } if provider.id() == "gamebanana" && u64::from(item) == 2)
    );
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
