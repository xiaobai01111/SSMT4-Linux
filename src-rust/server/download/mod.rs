//! 下载请求的所有权在提交时交给服务，目标指向调用方选定的卷。

mod control;
mod destination;
#[cfg(test)]
mod download_tests;
#[cfg(test)]
mod game_member_tests;
mod game_members;
#[cfg(test)]
pub(crate) mod http_fixture;
mod integrity;
mod job;
mod launcher;
mod limits;
#[cfg(test)]
mod mirror_tests;
mod persistence;
mod progress;
#[cfg(test)]
mod progress_tests;
mod proxy;
#[cfg(test)]
mod rate_tests;
mod recovery;
#[cfg(test)]
mod resume_tests;
mod scheduler;
mod service_lock;
mod storage;
mod task;
#[cfg(test)]
mod verify_tests;
pub(crate) use game_members::MemberPlan;
pub(crate) use integrity::hash_span;
pub use limits::{DOWNLOAD_SETTINGS_LIMIT, Limits, ui_download_config};
pub(crate) use progress::Meter;
pub use progress::TaskSnapshot;
pub(crate) use recovery::{
    CacheTransfer, cache_game_members, cache_release, cache_scan, cache_transfer_index, cache_transfer_shard, check_moving_targets,
    discard_finished, object_identity, transfer_binding,
};
pub(crate) use service_lock::lock_for_migration;
#[cfg(test)]
mod controls_tests;
#[cfg(test)]
mod range_tests;
#[cfg(test)]
mod retry_tests;
#[cfg(test)]
mod scheduler_tests;
mod transport;
use std::collections::HashSet;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
pub(crate) use transport::{bounded_http_agent, bounded_http_io};
use url::Url;

/// ID 独立于 URL 和路径，查询及控制操作使用相同的标识。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Deserialize, serde::Serialize)]
pub struct TaskId(pub i64);

/// 分块清单由调用方提供；顺序、长度和尾块共同决定摘要适用的表示。
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ChunkManifest {
    pub length: u64,
    pub chunk_size: u32,
    pub hashes: Vec<[u8; 32]>,
}

/// 从同一远端对象中读取已知成员；成员长度和摘要仍由请求单独固定。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct SourceRange {
    pub(crate) start: u64,
    pub(crate) total: u64,
}

/// 请求中的长度是调用方约束；服务器在传输时提供的长度另行记录。
#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub struct DownloadSpec {
    /// 顺序决定同一任务的首选来源，重定向产生的地址另行验证。
    pub sources: Vec<String>,
    // 路径的原始字节单独存于所有权记录，不要求 Linux 文件名为 UTF-8。
    #[serde(skip)]
    pub target: PathBuf,
    pub expected_length: Option<u64>,
    /// 仅调用方提供的摘要具有外部信任意义。
    pub sha256: Option<[u8; 32]>,
    // 官方整文件 MD5 仅用于本成员的验收，不能作为跨源 Range 分块凭据。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) md5: Option<[u8; 16]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_range: Option<SourceRange>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) launcher_installer: bool,
    pub chunks: Option<ChunkManifest>,
    /// 留空时继承服务设置；每个任务仍须取得全局资源配额。
    pub connections: Option<u16>,
    pub bytes_per_second: Option<u64>,
}

/// 阶段描述当前动作。暂停或取消请求须等写入者退出后才成为终态。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Queued,
    Probing,
    Downloading,
    /// 自动重试正在等待截止时间，调度器仍持有原任务。
    Backoff,
    /// 暂停意图已受理，写入工人排空后才能读取稳定断点。
    Pausing,
    Paused,
    Cancelling,
    Cancelled,
    Verifying,
    /// 已进入文件系统提交阶段，控制调用必须观察发布结果。
    Publishing,
    Completed,
    Failed,
    /// 本地状态无法证明同一份文件时保留现场。
    RecoveryConflict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    /// 传输可正常结束，但调用方没有提供可信摘要。
    Unverified,
    Verified,
}

/// 对上层保留任务控制与本地存储的失败类别，路径错误保留系统错误码。
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("{context}{0}", context = service_lock::io_context(.0))]
    Io(#[from] io::Error),
    #[error("下载文件完整性验证失败: {0}")]
    Integrity(#[source] io::Error),
    #[error("下载服务已停止接受请求")]
    Closed,
    #[error("下载来源失败: {0}")]
    Transport(String),
    #[error("{0}")]
    NetworkPaused(String),
    #[error("等待下一次下载尝试: {reason}")]
    Backoff { until: std::time::Instant, reason: String },
    #[error("下载任务失败: {0}")]
    TaskFailed(#[source] std::sync::Arc<DownloadError>),
    #[error("下载任务不存在")]
    UnknownTask,
    #[error("当前下载阶段不接受该操作: {0:?}")]
    State(Phase),
}

impl From<DownloadError> for io::Error {
    fn from(error: DownloadError) -> Self {
        match error {
            DownloadError::Io(error) => error,
            other => Self::other(other),
        }
    }
}

impl DownloadError {
    /// 文件不满足证据时保留完整性类别。读盘和控制中断继续返回各自的 I/O 原因。
    fn verification(cause: io::Error) -> Self {
        match cause.kind() {
            io::ErrorKind::InvalidData => Self::Integrity(cause),
            _ => Self::Io(cause),
        }
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// 禁止把带目录尾缀或上级组件的请求变成另一文件名，提交时还须固定实际目录。
fn validate_target(target: &Path) -> io::Result<()> {
    let leaf = target.as_os_str().as_bytes().rsplit(|&b| b == b'/').next();
    let simple_leaf = target.file_name().map(|s| s.as_bytes());
    if !target.is_absolute() || leaf != simple_leaf || target.components().any(|p| p == Component::ParentDir) {
        return Err(invalid("下载目标需要绝对父目录和明确的文件名"));
    }
    Ok(())
}

impl ChunkManifest {
    fn validate(&self, expected: Option<u64>) -> io::Result<()> {
        let width = u64::from(self.chunk_size);
        if width == 0 || !valid_length(self.length, expected) {
            return Err(invalid("可信分块清单的长度与任务不符"));
        }
        if self.length.div_ceil(width) != self.hashes.len() as u64 {
            return Err(invalid("可信摘要未准确覆盖文件"));
        }
        Ok(())
    }
}

/// 长度和偏移必须落在文件操作可表示的有符号范围内。
fn valid_length(length: u64, expected: Option<u64>) -> bool {
    length <= i64::MAX as u64 && expected.unwrap_or(length) == length
}

impl SourceRange {
    fn end(self, length: Option<u64>) -> io::Result<u64> {
        length
            .filter(|&length| length > 0)
            .and_then(|length| self.start.checked_add(length))
            .filter(|&end| end <= self.total && valid_length(self.total, None))
            .ok_or_else(|| invalid("来源区间必须非空且位于已知文件长度以内"))
    }
}

/// 去除片段后保留查询字符串。失败信息不携带 URL 中的签名或令牌。
fn source_url(raw: &str) -> io::Result<String> {
    let mut url = Url::parse(raw).map_err(|_| invalid("下载来源 URL 无效"))?;
    if !matches!(url.scheme(), "http" | "https") || !anonymous_host(&url) {
        return Err(invalid("来源需要无内嵌凭据的 HTTP 或 HTTPS URL"));
    }
    url.set_fragment(None);
    Ok(url.into())
}

fn anonymous_host(url: &Url) -> bool {
    url.has_host() && url.username().is_empty() && url.password().is_none()
}

impl DownloadSpec {
    /// 默认请求允许来源自报长度，任务是否已验证由实际校验结果决定。
    pub fn new(source: impl Into<String>, target: impl Into<PathBuf>) -> Self {
        Self {
            sources: vec![source.into()],
            target: target.into(),
            expected_length: None,
            sha256: None,
            md5: None,
            source_range: None,
            launcher_installer: false,
            chunks: None,
            connections: None,
            bytes_per_second: None,
        }
    }

    // 固定成员只允许连续读取，长度必须在构造网络请求前得到证明。
    fn validate_source_range(&mut self) -> io::Result<()> {
        let Some(range) = self.source_range else { return Ok(()) };
        range.end(self.expected_length)?;
        if self.md5.is_none() || self.launcher_installer || self.connections.is_some_and(|lanes| lanes != 1) {
            return Err(invalid("来源区间需要官方成员 MD5 和单连接普通下载"));
        }
        self.connections = Some(1);
        Ok(())
    }

    /// 规范化按原顺序去重。调用者可预检，服务提交时也独立执行本步骤。
    pub fn validated(mut self) -> io::Result<Self> {
        validate_target(&self.target)?;
        game_members::check_digest(&self)?;
        limits::check_request_connections(!self.sources.is_empty(), self.connections)?;
        if self.expected_length.is_some_and(|n| n > i64::MAX as u64) {
            return Err(invalid("预期长度超出支持范围"));
        }
        self.validate_source_range()?;
        if let Some(manifest) = &self.chunks {
            manifest.validate(self.expected_length)?;
        }
        let mut unique = HashSet::new();
        self.sources = self.sources.iter().map(|s| source_url(s)).collect::<io::Result<_>>()?;
        self.sources.retain(|url| unique.insert(url.clone()));
        launcher::check(&self)?;
        Ok(self)
    }
}

/// 长期存在的 Rust 下载服务。同步下载也经同一队列，因而遵守目标互斥和全局并发上限。
pub struct DownloadManager {
    scheduler: std::sync::Arc<scheduler::Scheduler>,
    core: std::sync::Arc<super::core::Core>,
    /// 重复关闭只允许一个调用者同时 join 和释放服务锁。
    stopping: std::sync::Mutex<()>,
}

impl DownloadManager {
    pub fn new() -> Result<Self, DownloadError> {
        Self::from_user(None)
    }

    /// 显式并发上限的宿主也使用同一个应用数据根、进程锁和恢复队列。
    pub fn with_limits(limits: Limits) -> Result<Self, DownloadError> {
        Self::from_user(Some(limits))
    }

    fn from_user(explicit: Option<Limits>) -> Result<Self, DownloadError> {
        use super::{
            config::{Config, Scope},
            filesystem::{UserDirs, locations, storage_volume},
        };
        let lease = locations::writer_session()?;
        let dirs = UserDirs::current()?;
        let data = dirs.open_data_dir()?;
        storage_volume::registered_devices(&dirs.data_dir(), &data)?;
        let config = Config::for_user()?;
        let database = config.directory_handle().try_clone()?;
        let settings = config.load(Scope::Global)?;
        let limits = match explicit {
            Some(value) => value,
            None => Limits::from_config(&settings)?,
        };
        // 恢复前先持有整个数据根的独占租约。
        let ownership = service_lock::ServiceLock::for_user(&dirs, data, lease)?;
        let store = persistence::Store::durable(&super::task_cache::root()?, ownership, Some(database))?;
        let client = transport::Client::with_proxy(limits, proxy::preference(&settings)?);
        Self::with_store(client, (limits, store))
    }

    #[cfg(test)]
    fn for_test(limits: Limits) -> Result<Self, DownloadError> {
        Self::with_client(transport::Client::configured(limits), limits)
    }

    /// 夹具服务拥有独立的任务缓存，执行与生产相同的恢复。
    #[cfg(test)]
    fn with_client(client: transport::Client, limits: Limits) -> Result<Self, DownloadError> {
        Self::with_store(client, (limits, persistence::Store::temporary()?))
    }

    fn with_store(client: transport::Client, runtime: (Limits, persistence::Store)) -> Result<Self, DownloadError> {
        let core = std::sync::Arc::new(super::core::Core::new());
        core.start(|| Ok(())).map_err(io::Error::other)?;
        let scheduler = scheduler::Scheduler::attach(&core, client, runtime)?;
        Ok(Self { scheduler, core, stopping: Default::default() })
    }

    pub fn submit(&self, spec: DownloadSpec) -> Result<TaskId, DownloadError> {
        self.scheduler.submit(spec, game_members::Submitter::External)
    }

    /// 归档占用与版本任务绑定同时提交；正文不会在缺少业务所有者时派发。
    pub(crate) fn submit_job(&self, spec: DownloadSpec, owner: (i64, &str), parent: &std::fs::File) -> Result<TaskId, DownloadError> {
        self.scheduler.submit(spec, game_members::Submitter::Version(owner, parent))
    }

    /// 仅供刚完成下载的安装器核对只读句柄；缓存命中和跨进程重开须重新计算摘要。
    pub(crate) fn verified_file(&self, task: TaskId, file: &std::fs::File, digest: &[u8; 32]) -> Result<bool, DownloadError> {
        Ok(self.scheduler.journal()?.verified_file(task, file, digest)?)
    }

    pub fn snapshot(&self, id: TaskId) -> Result<TaskSnapshot, DownloadError> {
        self.scheduler.snapshot(id)
    }

    /// 等待已暂停或已结束的任务。排队的任务仍会被服务在适当时机派发。
    pub fn wait(&self, id: TaskId) -> Result<TaskSnapshot, DownloadError> {
        self.scheduler.wait(id)
    }

    /// 返回独立快照，读取结果不会延长文件槽的占用。
    pub fn list(&self) -> Vec<TaskSnapshot> {
        self.scheduler.list()
    }

    pub fn download(&self, spec: DownloadSpec) -> Result<(u64, Integrity), DownloadError> {
        let id = self.submit(spec)?;
        let snapshot = self.wait(id)?;
        match (snapshot.total, snapshot.integrity) {
            (Some(length), Some(integrity)) if snapshot.phase == Phase::Completed => Ok((length, integrity)),
            _ => Err(snapshot.error.map_or(DownloadError::State(snapshot.phase), DownloadError::TaskFailed)),
        }
    }

    /// 先拒绝提交，再请求 Core 停止并等待所有工人。等待期间仍可查询任务状态。
    pub fn shutdown(&self) -> Result<(), DownloadError> {
        let _closing = task::locked(&self.stopping);
        self.scheduler.stop_accepting();
        // Core 汇集所有工作者回执后可能仍报告错误；服务锁仍须释放。
        let stopped = self.core.stop().map_err(io::Error::other);
        let closed = self.scheduler.close_journal();
        match (stopped, closed) {
            (Err(work), Err(db)) => Err(io::Error::other(format!("下载停机失败：{work}；日志关闭失败：{db}")).into()),
            (work, db) => Ok(work.and(db)?),
        }
    }
}

impl Drop for DownloadManager {
    fn drop(&mut self) {
        // 显式 shutdown 供宿主接收关闭错误；丢弃最后一个句柄时同样收尾。
        let _closed = self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_sources_target_and_identity_before_submission() {
        // 锚点与默认端口不改变请求目标；用户查询字符串仍参与资源身份。
        let mut spec = DownloadSpec::new("https://EXAMPLE.test:443/a?q=a#top", "/tmp/example");
        spec.sources.push("https://example.test/a?q=a".into());
        assert_eq!(spec.validated().unwrap().sources, ["https://example.test/a?q=a"]);
        for raw in ["ftp://example.test/a", "https://name:secret@example.test/a", "/relative"] {
            assert!(DownloadSpec::new(raw, "/tmp/file").validated().is_err());
        }
        for path in ["relative", "/tmp/../file", "/tmp/file/", "/tmp/file/.", "/"] {
            assert!(DownloadSpec::new("http://localhost/a", path).validated().is_err());
        }
    }

    #[test]
    fn rejects_incomplete_or_contradictory_manifest() {
        // 尾块不是整块宽度，两个有序摘要应当精确覆盖五个字节。
        let mut spec = DownloadSpec::new("http://localhost", "/tmp/file");
        spec.chunks = Some(ChunkManifest { length: 5, chunk_size: 4, hashes: vec![[0; 32]; 2] });
        assert!(spec.clone().validated().is_ok());
        spec.expected_length = Some(4);
        assert!(spec.clone().validated().is_err());
        spec.expected_length = None;
        spec.chunks.as_mut().unwrap().hashes.pop();
        assert!(spec.validated().is_err());
    }
}
