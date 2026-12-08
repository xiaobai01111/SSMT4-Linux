//! 同步 HTTP/HTTPS 传输。调用方拥有文件写权、发布和任务状态。

mod client;
mod continuation;
mod deadline;
mod error;
mod http_failure;
mod manifest;
mod network_error;
mod range;
pub(super) mod rate_limit;
mod received;
mod representation;
mod resolver;
mod response;
mod resume;
mod retry;
mod retry_attempt;
mod retry_log;
mod retry_state;
mod socket;
mod source;
mod span;
mod workers;

pub(super) use client::Client;
pub(super) use error::TransferError;
pub(super) use representation::Representation;
pub(super) use resume::RangeResume;
pub(super) use retry::RetryBudget;

use super::{ChunkManifest, SourceRange};
use manifest::Manifest;
use range::Probe;
use rate_limit::TaskLimiter;
use received::{InFlight, Observer, Reading};
use response::Stream;
use retry::{RetryKey, Unit};
use span::Span;
use std::time::Duration;
use std::{io, io::ErrorKind};
use ureq::{
    Agent,
    config::Config,
    unversioned::transport::{ConnectProxyConnector, Connector, RustlsConnector},
};
use url::Url;

// 站点适配器继续自己验证重定向和凭据；这里仅提供同样有界的 DNS、TCP 与 TLS。
pub(crate) fn bounded_http_agent(config: Config) -> Agent {
    let connector = ConnectProxyConnector::default().chain(socket::SocketConnector).chain(RustlsConnector::default());
    Agent::with_parts(config, connector, resolver::SystemResolver)
}

/// 单次网络交互受时限约束，而不是限制整份大附件在同一时限内传完。
pub(crate) fn bounded_http_io<T>(work: impl FnOnce() -> T) -> T {
    deadline::during(Duration::from_secs(12), &|| false, work)
}

/// 供任务快照统计接收量及工作缓冲的释放。
#[derive(Clone, Copy)]
pub(super) enum TransferEvent {
    /// 探测和顺序流只增加接收量；Range 私有缓冲同时增加在途量。
    Received { bytes: usize, buffered: bool },
    /// 已交给接收者写入或已被丢弃，从网络的在途量扣除。
    Released { bytes: usize },
}

type Stop<'a> = dyn Fn() -> bool + Sync + 'a;
const BUFFER_BYTES: usize = 32 * 1024;
pub(super) const MAX_BLOCK_BYTES: usize = 8 * 1024 * 1024;

/// 只允许调用方持有写权。区间模式交付已验完的整块，可能乱序但不会重叠。
pub(super) trait Sink {
    fn begin(&mut self, representation: &Representation) -> io::Result<()>;
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()>;
    /// 收到此调用时旧工人已全部退出，调用者应隔离旧暂存并建立新的写入代。
    fn restart(&mut self) -> io::Result<()>;

    /// 接收方仅返回完整、可重用且按起点升序排列的已确认块。
    fn resume(&self) -> Option<RangeResume> {
        None
    }
}

/// 连接数由服务分配，块长同时限制单次 HTTP 响应与每条连接的内存。
pub(super) struct TransferOptions {
    pub(super) lanes: usize,
    pub(super) chunk_size: usize,
}

/// 默认保持原来的单连接行为，除非调用者显式获得多个连接名额。
impl Default for TransferOptions {
    fn default() -> Self {
        Self { lanes: 1, chunk_size: 1024 * 1024 }
    }
}

/// 一次传输的来源和配置在开始后不再改变。
pub(super) struct TransferRequest<'a> {
    /// 已按调用方顺序校验的镜像地址，选源结果在任务多次调度间保持。
    pub(super) sources: &'a [String],
    pub(super) options: &'a TransferOptions,
    pub(super) retry: &'a RetryBudget,
    /// 可信块摘要是不同资源之间复用数据的唯一依据。
    pub(super) chunks: Option<&'a ChunkManifest>,
    /// 即使服务端未给正文尺寸，也必须在字节交付和 EOF 上落实该约束。
    pub(super) expected_length: Option<u64>,
    pub(super) source_range: Option<SourceRange>,
    pub(super) observer: Option<&'a Observer<'a>>,
    pub(super) limiter: Option<&'a TaskLimiter>,
}

/// 所有临时工人共享配置与停止信号，但由调用线程独立写入。
#[derive(Clone, Copy)]
struct Run<'a> {
    client: &'a Client,
    retry: &'a RetryBudget,
    stop: &'a Stop<'a>,
    lanes: usize,
    chunk_size: usize,
    manifest: Option<Manifest<'a>>,
    expected_length: Option<u64>,
    source_range: Option<(Span, u64)>,
    observer: Option<&'a Observer<'a>>,
    limiter: Option<&'a TaskLimiter>,
    source_index: usize,
}

impl Client {
    /// 每次调用只拥有一项来源，顺序请求和各分段均受同一个停止条件。
    pub(super) fn transfer(&self, request: TransferRequest<'_>, sink: &mut dyn Sink, stop: &Stop<'_>) -> Result<u64, TransferError> {
        let run = Run::new(self, &request, stop)?;
        let result = source::transfer(run, request.sources, sink);
        if result.as_ref().is_err_and(|cause| cause.interrupted() || matches!(cause, TransferError::Backoff(_))) {
            // 暂停和退避都已排空整组；不能让被协作中止的兄弟块在下次派工时仍标为 Active。
            request.retry.interrupt()?;
        }
        result
    }
}

impl<'a> Run<'a> {
    /// 开始探测前确认参数有界，避免恶意输入直接决定线程数或堆内存。
    fn new(client: &'a Client, request: &TransferRequest<'a>, stop: &'a Stop<'a>) -> Result<Self, TransferError> {
        let options = request.options;
        let lanes = options.lanes;
        let manifest = request.chunks.map(Manifest::checked).transpose()?;
        let chunk_size = manifest.map_or(options.chunk_size, Manifest::width);
        let max_lanes = usize::from(super::limits::MAX_FILE_CONNECTIONS);
        if !(1..=max_lanes).contains(&lanes) || !(1..=MAX_BLOCK_BYTES).contains(&options.chunk_size) {
            return Err(TransferError::Worker(io::Error::new(ErrorKind::InvalidInput, "连接数或块大小超出上限")));
        }
        let source_range = request
            .source_range
            .map(|range| range.end(request.expected_length).map(|end| (Span { start: range.start, end }, range.total)))
            .transpose()
            .map_err(TransferError::Worker)?;
        Ok(Self {
            client,
            retry: request.retry,
            stop,
            lanes,
            chunk_size,
            manifest,
            expected_length: request.expected_length,
            source_range,
            observer: request.observer,
            limiter: request.limiter,
            source_index: 0,
        })
    }

    /// 探测和顺序响应使用普通读取；分段工人绑定自己的停止信号与在途回执。
    fn reading<'r>(&'r self, stop: &'r Stop<'r>, ticket: Option<&'r InFlight<'r>>) -> Reading<'r> {
        Reading { timeout: self.client.timeout, stop, observer: self.observer, ticket, limiter: self.limiter }
    }

    /// 来源索引分别绑定冷却和表示，所有尝试仍共用任务停止条件。
    fn with_source(mut self, source_index: usize) -> Self {
        self.source_index = source_index;
        self
    }

    /// 恢复时依据原来源选择续传验证或跨镜像验证。
    fn transfer(&self, source: Url, sink: &mut dyn Sink) -> Result<u64, TransferError> {
        check_stop(self.stop)?;
        // 成员只可从固定区间读取，不能探测、拼接旧文件或退回整文件请求。
        if self.source_range.is_some() {
            return self.sequential(source, sink);
        }
        match sink.resume() {
            Some(resumed) if resumed.representation.source_index == self.source_index => {
                let result = continuation::transfer(resumed, self, sink);
                self.after_ranged(source, sink, result)
            }
            Some(resumed) => self.new_mirror(source, resumed, sink),
            None => self.initial(source, sink),
        }
    }

    /// 可信块只在新源同样能按相同布局定位时复用，旧 URL 和标签不会随块迁移。
    fn new_mirror(&self, source: Url, old: RangeResume, sink: &mut dyn Sink) -> Result<u64, TransferError> {
        if !self.manifest.is_some_and(Manifest::fits_in_memory) {
            sink.restart().map_err(TransferError::Write)?;
            return self.initial(source, sink);
        }
        match self.probe(source.clone())? {
            Probe::Ranged(representation) => {
                let resume = RangeResume { representation, confirmed: old.confirmed };
                let result = continuation::transfer(resume, self, sink);
                self.after_ranged(source, sink, result)
            }
            probe => {
                sink.restart().map_err(TransferError::Write)?;
                self.accept_probe(source, probe, sink)
            }
        }
    }

    /// 探测返回 200 时直接接收该响应，避免新开请求重复拉取该实体。
    fn initial(&self, source: Url, sink: &mut dyn Sink) -> Result<u64, TransferError> {
        let use_ranges = self.manifest.map_or(self.lanes > 1, Manifest::fits_in_memory);
        // 已派过的顺序请求必须先走其持久预算，不能用探测绕过发送授权。
        if !use_ranges || self.retry.has_pending(self.key(Unit::Stream)) {
            return self.sequential(source, sink);
        }
        let probe = self.probe(source.clone())?;
        self.accept_probe(source, probe, sink)
    }

    /// 单流重试也可能再次探测，但到期前不得请求同一来源。
    fn probe(&self, source: Url) -> Result<Probe, TransferError> {
        self.retry.ready(self.key(Unit::Stream))?;
        self.retry.once(self.key(Unit::Probe), self.stop, || range::probe(self.client, source, self))
    }

    /// 探测结果决定消费当前响应、派区间工人或从零重开。
    fn accept_probe(&self, source: Url, probe: Probe, sink: &mut dyn Sink) -> Result<u64, TransferError> {
        match probe {
            Probe::Whole(identity, stream) => self.retry.once(self.key(Unit::Stream), self.stop, || self.copy(identity, stream, sink)),
            Probe::Ranged(identity) => self.parallel(source, &identity, sink),
            Probe::Sequential => self.sequential(source, sink),
        }
    }

    /// 选择分段后，先向接收者确认表示，再开始并行领取区间。
    fn parallel(&self, source: Url, representation: &Representation, sink: &mut dyn Sink) -> Result<u64, TransferError> {
        let length = representation.length.ok_or(TransferError::Protocol("区间表示缺少总长"))?;
        let blocks = resume::Blocks::new(length, self.chunk_size as u64);
        sink.begin(representation).map_err(TransferError::Write)?;
        let result = workers::ranged((representation, blocks), self, sink);
        self.after_ranged(source, sink, result)
    }

    /// 只有远端不满足旧表示条件时才降级。错误 206 和短读会返回原始错误。
    fn after_ranged(&self, source: Url, sink: &mut dyn Sink, result: Result<u64, TransferError>) -> Result<u64, TransferError> {
        if matches!(result, Err(TransferError::RestartStream)) {
            // 工人已经退出，切代以后不会再写入旧数据。
            check_stop(self.stop)?;
            sink.restart().map_err(TransferError::Write)?;
            return self.sequential(source, sink);
        }
        result
    }

    /// 顺序传输从原始来源开始，镜像和重试仍须保留固定区间。
    fn sequential(&self, source: Url, sink: &mut dyn Sink) -> Result<u64, TransferError> {
        self.retry.once(self.key(Unit::Stream), self.stop, || {
            let (identity, stream) = match self.source_range {
                Some(member) => range::member(source, member, self)?,
                None => {
                    let (effective, response) = self.client.open_stream(source, self.stop)?;
                    range::whole(effective, response, self)?
                }
            };
            self.copy(identity, stream, sink)
        })
    }

    /// 镜像使用不同的单元和冷却键，累计预算仍由任务共用。
    fn key(&self, unit: Unit) -> RetryKey {
        RetryKey { source: self.source_index, unit }
    }

    /// 顺序表示也必须经过身份长度及可信清单检查才可提交。
    fn copy(&self, mut identity: Representation, mut stream: Stream, sink: &mut dyn Sink) -> Result<u64, TransferError> {
        self.check_length(identity.length)?;
        // 响应头先验证，再建立暂存和持久化该响应代表的身份。
        if let Some(manifest) = self.manifest {
            identity.length = Some(manifest.length());
            sink.begin(&identity).map_err(TransferError::Write)?;
            return manifest.copy(&mut stream, (self, sink));
        }
        identity.length = identity.length.or(self.expected_length);
        sink.begin(&identity).map_err(TransferError::Write)?;
        copy_stream(&mut stream, sink, self)
    }

    /// 已知长度冲突是来源的协议错误，可由另一个来源完成任务。
    fn check_length(&self, length: Option<u64>) -> Result<(), TransferError> {
        if let Some(manifest) = self.manifest {
            manifest.check_length(length)?;
        }
        if let (Some(actual), Some(expected)) = (length, self.expected_length)
            && actual != expected
        {
            return Err(TransferError::Protocol("来源长度与调用方预期不同"));
        }
        Ok(())
    }
}

fn copy_stream(stream: &mut Stream, sink: &mut dyn Sink, run: &Run<'_>) -> Result<u64, TransferError> {
    // 固定缓冲区避免响应体大小决定内存占用。
    let mut buffer = [0u8; BUFFER_BYTES];
    let mut offset = 0u64;
    let reading = run.reading(run.stop, None);
    loop {
        let count = stream.next_bytes(&mut buffer, &reading)?;
        if count == 0 {
            let length = finish(stream.length, offset)?;
            run.check_length(Some(length))?;
            return Ok(length);
        }
        let next = check_offset(offset, count, stream.length.or(run.expected_length))?;
        // 上层依次接收单流数据。真实文件系统异常必须直接返回。
        sink.write_at(offset, &buffer[..count]).map_err(TransferError::Write)?;
        offset = next;
    }
}

fn check_offset(offset: u64, count: usize, expected: Option<u64>) -> Result<u64, TransferError> {
    // 偏移及剩余范围必须先验证，再交给暂存的所有者。
    let next = offset.checked_add(count as u64).ok_or(TransferError::Protocol("正文长度溢出"))?;
    if expected.is_some_and(|length| next > length) {
        return Err(TransferError::Protocol("正文超出声明长度"));
    }
    Ok(next)
}

fn finish(expected: Option<u64>, length: u64) -> Result<u64, TransferError> {
    // 未知长度按 HTTP 定界完成。已知长度则必须精确收齐，提前结束无法发布。
    if expected.is_some_and(|expected| expected != length) {
        return Err(TransferError::read_failure(ErrorKind::UnexpectedEof));
    }
    Ok(length)
}

fn check_stop(stop: &Stop<'_>) -> Result<(), TransferError> {
    // 包围每次可能阻塞的网络调用，停止后不再向接收者交付字节。
    if stop() { Err(TransferError::Stopped) } else { Ok(()) }
}

#[cfg(test)]
mod tests;
