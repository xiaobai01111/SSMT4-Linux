//! 普通发布、全量恢复与独立 Runtime 同步共用随包信任、候选验证和活动指针。
mod files;
use super::{
    Disk, Store,
    git_source::Source,
    http_source::HttpSource,
    invalid,
    origins::{Origin, Origins},
    progress, templates,
};
use crate::server::filesystem::runtime::release::{Candidate, Distribution, State, Verified, bundled_root, open_store};
use crate::server::resource_version::ResourceVersion;
use files::Offer;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    process::{Command, Stdio},
};

pub(super) const INDEX: &str = "Runtime/sources.toml";
pub(super) const ID: &str = "Runtime";
// 与持久记录共用上限，防止子进程在读取标准输入时扩大候选预算。
const RECORD_LIMIT: u64 = 8 << 20;

// 来源只从程序随包总索引读取，不读取可编辑的资源镜像。
fn origins() -> io::Result<Origins> {
    let bundle = bundled_root()?.parent().ok_or_else(|| invalid("无法定位随包资源目录"))?.to_owned();
    let index = super::manifest::INDEX;
    let entries = templates::load(&bundle, index)?.as_deref().map(Origins::snapshot).transpose()?.flatten().unwrap_or_default();
    Ok(Origins { path: bundle.join(index), entries: entries.into_iter().filter(Origin::full_restore).collect() })
}

// 远程来源须与随包登记的完整配置一致。同名镜像或改过模板的来源没有授权。
pub(super) fn authorized(origin: &Origin) -> io::Result<bool> {
    let key = origin.key()?;
    let trusted = origins()?;
    for registered in trusted.entries {
        if registered.key()? == key {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn remote_path(path: &str) -> bool {
    // 普通索引的控制文件不属于 Runtime，额外子模块也受相对路径语法约束。
    path == INDEX || path.strip_prefix("Runtime/").is_some_and(crate::server::filesystem::runtime::valid_path)
}

pub(super) fn parent_paths(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(offset, _)| &path[..offset])
}

// 业务缓存不得提前采用候选。子进程只从管道收原文，不带当前窗体的环境或用户档案。
fn validate_candidate(candidate: &Verified) -> io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("runtime-validate")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    // 写管道失败仍回收验证进程，并优先保留验证回执中的具体错误。
    let sent = child.stdin.take().ok_or_else(|| invalid("缺少运行声明校验管道"))?.write_all(candidate.record());
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(invalid(format!("Runtime 运行声明校验失败：{}", String::from_utf8_lossy(&output.stderr))));
    }
    sent
}

// 校验助手重新检查交付内容和摘要后在本线程验证业务规则，没有发布权限。
pub fn validate_runtime(args: &[OsString], _out: impl Write) -> io::Result<()> {
    if !args.is_empty() {
        return Err(invalid("运行声明校验不接受参数"));
    }
    let mut record = Vec::new();
    io::stdin().lock().take(RECORD_LIMIT + 1).read_to_end(&mut record)?;
    if record.len() as u64 > RECORD_LIMIT {
        return Err(invalid("运行声明超过校验大小限制"));
    }
    let candidate = Candidate::decode_verified(&Distribution::load()?, record)?;
    candidate.validate(|| {
        crate::server::metadata::browser::validate_runtime_preferences()?;
        crate::server::migoto::validate_runtime()?;
        crate::server::proton::validate_runtime()?;
        crate::server::game_launch::validate_runtime()
    })
}

// 当前宿主继续使用启动时的选择，报告已保存的下次启动版本。
fn receipt(host: &Distribution, state: Option<State>, changed: bool) -> Value {
    let source = remote_configured(host);
    let mut result = json!({
        "configured": matches!(source, Ok(true)),
        "version": effective(host, state.as_ref()).to_string(),
        "bundledVersion": host.version().to_string(),
        "rollback": state.as_ref().is_some_and(State::can_rollback),
        "restart": changed || state.as_ref().is_some_and(|value| value.pending_restart(host.version())),
    });
    // 来源损坏不能让已提交的本地选择看似失败。仍向调用方交付独立的配置诊断。
    if let Err(error) = source {
        result["sourceError"] = json!(error.to_string());
    }
    result
}

fn remote_configured(host: &Distribution) -> io::Result<bool> {
    // 回滚不依赖联网。没有随包来源时仅停用在线检测。
    Ok(host.configured() && !origins()?.entries.is_empty())
}

// 只读维护入口不建立用户快照目录。
fn state(host: &Distribution) -> io::Result<Option<State>> {
    Ok(State::selection(host)?.0)
}

fn installed_host() -> io::Result<Option<Distribution>> {
    // 旧程序可只带普通清单。存在的随包声明损坏时仍保留真实错误。
    match Distribution::load() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

pub(super) fn configured(disk: &Disk) -> io::Result<bool> {
    // 工作树也参与版本列表，但不会用用户快照替换当前代码使用的声明。
    if disk.is_worktree() {
        return Ok(false);
    }
    installed_host()?.as_ref().map(remote_configured).transpose().map(Option::unwrap_or_default)
}

fn effective(host: &Distribution, state: Option<&State>) -> ResourceVersion {
    state.map_or(host.version(), State::current).max(host.version())
}

fn local(disk: &Disk) -> io::Result<Option<ResourceVersion>> {
    if disk.is_worktree() {
        return crate::server::filesystem::runtime::worktree_version();
    }
    installed_host()?.map(|host| Ok(effective(&host, state(&host)?.as_ref()))).transpose()
}

impl Store {
    // Runtime 版号只加入回执。旧 package.toml 仍由普通清单和总索引维护。
    pub(super) fn package(&self) -> io::Result<super::Ledger> {
        Ok(self.ledger.with_runtime(local(&self.disk)?))
    }
}

// 普通预览缓存不记录 Runtime 授权。票据覆盖候选及本机选择，以便发现检测后的手动回滚。
pub(super) fn extend_preview(result: &mut Value, source: &impl Source, commit: &str) -> io::Result<()> {
    let host = installed_host()?.filter(Distribution::configured);
    result["runtimeConfigured"] = json!(host.is_some());
    let Some(host) = host else { return Ok(()) };
    let Some(mut offer) = Offer::fetch(source, &host, commit)? else { return Ok(()) };
    let version = offer.version;
    let current = effective(&host, offer.local.as_ref());
    result["remote"][ID] = json!(version);
    result["runtimeRevision"] = json!(offer.local.as_ref().map_or(0, State::revision));
    let status = if offer.held() {
        "rolledBack"
    } else if let Some(pending) = offer.publication(&host, false)? {
        result["runtimeDigest"] = json!(pending.ticket());
        result["available"] = json!(true);
        if version == current { "pending" } else { "remoteNewer" }
    } else if version == current {
        "synced"
    } else {
        "localNewer"
    };
    result["statuses"][ID] = json!(status);
    Ok(())
}

// 恢复窗口票据时即使版本号相同，也要撤下跨越本机发布或回滚的比较结果。
pub(super) fn matches_selection(preview: &Value) -> io::Result<bool> {
    let Some(revision) = preview["runtimeRevision"].as_u64() else { return Ok(true) };
    let state = open_store(false)?.map(|dir| State::load(&dir)).transpose()?.flatten();
    Ok(revision == state.as_ref().map_or(0, State::revision))
}

pub(super) enum Approval<'a> {
    // CLI 的明确来源和提交是本次操作的授权；桌面票据还包含已经核验的候选摘要。
    Direct,
    // 没有候选摘要的普通票据从未授权更新运行声明。
    Preview(Option<&'a str>),
}

impl Approval<'_> {
    fn confirm(&self, pending: Option<&Publication>) -> io::Result<()> {
        if let Self::Preview(Some(digest)) = self
            && pending.is_none_or(|item| item.ticket() != *digest)
        {
            return Err(invalid("Runtime 候选与预览不同，请重新检测"));
        }
        Ok(())
    }
}

pub(super) struct Publication {
    host: Distribution,
    candidate: Verified,
    revision: u64,
    manual: bool,
}

impl Publication {
    fn ticket(&self) -> String {
        // 绑定操作类型，普通预览不能充当手动重新应用的确认。
        templates::digest(format!("{}:{}:{}", self.revision, self.manual, self.candidate.digest).as_bytes())
    }

    fn save(self) -> io::Result<State> {
        State::publish(&required_store(true)?, &self.host, (self.candidate, self.revision, self.manual))
    }
}

pub(super) fn prepare(source: &impl Source, commit: &str, approval: Approval<'_>) -> io::Result<Option<Publication>> {
    if matches!(approval, Approval::Preview(None)) {
        return Ok(None);
    }
    // 应用入口与预览共用差异计算，既能服务显式导入，也能处理没有 Runtime 的旧仓库。
    let publication = if let Some(host) = installed_host()?.filter(Distribution::configured) {
        let offer = Offer::fetch(source, &host, commit)?;
        offer.map(|mut item| item.publication(&host, false)).transpose()?.flatten()
    } else {
        None
    };
    approval.confirm(publication.as_ref())?;
    Ok(publication)
}

pub(super) fn publish(pending: Option<Publication>) -> io::Result<bool> {
    let Some(pending) = pending else { return Ok(false) };
    let version = pending.candidate.version;
    progress::current(ID);
    // 即使预检后另一窗口同步或回滚，发布时仍在中央选择锁内重查版本门禁。
    pending.save()?;
    progress::finished(ID, Some(version));
    Ok(true)
}

// 独立预览保留重新应用的操作入口，显式标注自动同步将跳过的内容。
fn check(host: &Distribution, id: Option<&str>) -> io::Result<Value> {
    let catalog = origins()?;
    if catalog.entries.is_empty() {
        return Err(invalid("随包未登记支持 Runtime 的固定提交来源"));
    }
    let origin = catalog.selected(id)?;
    let source = HttpSource::latest(origin)?;
    let mut offer = required_offer(&source, host)?;
    let held = offer.held();
    let candidate = offer.publication(host, true)?;
    let mut status = receipt(host, offer.local, false);
    status["held"] = json!(held);
    Ok(json!({"commit":source.commit, "origin": origin.key()?, "digest":candidate.as_ref().map(Publication::ticket),
              "version":offer.version.to_string(), "available":candidate.is_some(), "status":status}))
}

// 普通更新兼容没有入口的旧仓库，单独请求 Runtime 时需要明确告知缺少入口。
fn required_offer(source: &HttpSource<'_>, host: &Distribution) -> io::Result<Offer> {
    Offer::fetch(source, host, &source.commit)?.ok_or_else(|| invalid("资源仓库的该提交尚未提供 Runtime/sources.toml"))
}

struct Confirmation<'a> {
    commit: &'a str,
    source: &'a str,
    digest: &'a str,
}

// 重新核对预览来源和快照身份，绝不重新查分支头。
fn apply(host: &Distribution, confirmation: Confirmation<'_>) -> io::Result<Value> {
    let catalog = origins()?;
    let source = HttpSource::pinned(catalog.confirmed(Some(confirmation.source))?, confirmation.commit)?;
    let candidate = required_offer(&source, host)?.publication(host, true)?;
    Approval::Preview(Some(confirmation.digest)).confirm(candidate.as_ref())?;
    let selected = candidate.ok_or_else(|| invalid("Runtime 没有待应用的变更"))?;
    // 最后在选择锁内复查预览期间的本机修订号。
    let state = selected.save()?;
    Ok(receipt(host, Some(state), true))
}

// 回滚只调整本机选择，不需要访问资源源。
fn rollback(host: &Distribution) -> io::Result<Value> {
    let state = State::rollback(&required_store(false)?, host)?;
    Ok(receipt(host, Some(state), true))
}

// 仅在已验证的候选落盘时建立目录。回滚缺少档案会明确报告失败。
fn required_store(create: bool) -> io::Result<std::fs::File> {
    open_store(create)?.ok_or_else(|| invalid("Runtime 快照目录不可用"))
}

pub(super) fn command(action: &str, args: &[OsString]) -> io::Result<Value> {
    if action == "runtime-status" && args.is_empty() {
        return status();
    }
    super::require_installed_resources()?;
    let host = Distribution::load()?;
    if !host.configured() {
        return Err(invalid("随包 Runtime 缺少有效索引版本，独立同步不可用"));
    }
    dispatch(&host, action, args)
}

// 开发模式只使用工作树，与正式安装版本无交叉读写。
fn status() -> io::Result<Value> {
    if crate::server::development::storage_resources()?.is_some() {
        return Ok(json!({"configured":false,"worktree":true}));
    }
    let host = Distribution::load()?;
    // 普通版本读取继续上报校验失败。独立状态入口还要让用户能主动核对并恢复上次版本。
    match state(&host) {
        Ok(state) => Ok(receipt(&host, state, false)),
        Err(error) => damaged_status(&host, error),
    }
}

fn damaged_status(host: &Distribution, error: io::Error) -> io::Result<Value> {
    // 损坏正文不进入版本回执，只用选择记录决定是否有可尝试重新校验的上次快照。
    let message = error.to_string();
    let state = State::load(&required_store(false)?)?.ok_or(error)?;
    let mut result = receipt(host, None, false);
    for (key, value) in [("rollback", json!(state.can_rollback())), ("verified", json!(false)), ("error", json!(message))] {
        result[key] = value;
    }
    Ok(result)
}

fn dispatch(host: &Distribution, action: &str, args: &[OsString]) -> io::Result<Value> {
    use super::command::{usage, utf8};

    match (action, args) {
        ("runtime-check", []) => check(host, None),
        ("runtime-check", [id]) => check(host, Some(utf8(id)?)),
        ("runtime-apply", [commit, source, digest]) => {
            let confirmation = Confirmation { commit: utf8(commit)?, source: utf8(source)?, digest: utf8(digest)? };
            apply(host, confirmation)
        }
        ("runtime-rollback", []) => rollback(host),
        _ => Err(usage()),
    }
}
