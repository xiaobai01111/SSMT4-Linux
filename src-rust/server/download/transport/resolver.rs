//! 从系统 NSS 获取地址。隔离阻塞调用使下载工人无需等待不受控的 DNS 线程。

use super::deadline::Deadline;
use std::{
    io::Read,
    net::{IpAddr, SocketAddr},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::Duration,
};
use ureq::{
    Error,
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::NextTimeout,
    },
};

/// 解析记录数须符合 ureq 内部固定地址数组的容量。
const MAX_ADDRESSES: usize = 16;
/// 单次查询输出即便由系统助手生成，也不能无限读入内存。
const MAX_OUTPUT: u64 = 8192;
/// 只在 getent 运行中暂停，不占用额外后台线程。
const POLL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug)]
/// 区分系统缺少助手、NSS 未提供地址、以及助手自身异常。
pub(in super::super) enum DnsFailure {
    Unavailable,
    NoAddress,
    LookupFailed,
}

impl std::fmt::Display for DnsFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "无法启动系统 DNS 查询助手 getent",
            Self::NoAddress => "系统 DNS 查询未返回地址",
            Self::LookupFailed => "系统 DNS 查询助手异常退出",
        })
    }
}

impl std::error::Error for DnsFailure {}

#[derive(Debug)]
pub(super) struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve(&self, uri: &Uri, _: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
        let host = uri.host().ok_or(Error::HostNotFound)?;
        let port = uri.port_u16().unwrap_or_else(|| default_port(uri));
        // 已是字面地址时无需启动 DNS 进程，也不会被代理或本机搜索域改写。
        let mut addresses = self.empty();
        if let Ok(ip) = host.trim_matches(['[', ']']).parse() {
            addresses.push(SocketAddr::new(ip, port));
            return Ok(addresses);
        }

        // ahosts 可能为不同套接字类型重复返回同一 IP。
        let output = lookup(host, timeout)?;
        for ip in addresses_in(&output) {
            let addr = SocketAddr::new(ip, port);
            if !addresses.contains(&addr) {
                addresses.push(addr);
            }
            if addresses.len() == MAX_ADDRESSES {
                break;
            }
        }
        if addresses.is_empty() {
            return Err(Error::Other(Box::new(DnsFailure::NoAddress)));
        }
        Ok(addresses)
    }
}

/// URL 已由客户端验证，省略端口时使用所选协议的默认端口。
fn default_port(uri: &Uri) -> u16 {
    if uri.scheme_str() == Some("https") { 443 } else { 80 }
}

/// 每行首字段是地址，其余字段是套接字类型和别名。
fn addresses_in(output: &str) -> impl Iterator<Item = IpAddr> {
    output.lines().filter_map(|line| {
        let address = line.split_whitespace().next()?.parse();
        address.ok()
    })
}

fn lookup(host: &str, timeout: NextTimeout) -> Result<String, Error> {
    // 使用系统安装位置，解析域名时不借助 shell，亦不执行调用方 PATH 内的任意程序。
    let helper = crate::server::system::getent_path().map_err(|_| Error::Other(Box::new(DnsFailure::Unavailable)))?;
    let child = Command::new(helper)
        .args(["ahosts", "--", host])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Error::Other(Box::new(DnsFailure::Unavailable)))?;
    // 注册回收后再开始等待，后续失败也不会留下未回收的进程。
    let mut lookup = Lookup(child);
    let status = lookup.wait(Deadline::new(timeout)?)?;
    // getent 的未找到状态也可能反映 NSS 的短期故障。
    match status.code() {
        Some(0) => lookup.output(),
        Some(2) => Err(Error::Other(Box::new(DnsFailure::NoAddress))),
        _ => Err(Error::Other(Box::new(DnsFailure::LookupFailed))),
    }
}

/// 借助 Drop 覆盖正常结束、超时及调用时出错三条退出路径。
struct Lookup(Child);

impl Lookup {
    fn wait(&mut self, deadline: Deadline) -> Result<ExitStatus, Error> {
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            // 每轮按剩余时间缩短轮询间隔，短超时不会多支付一个轮询周期。
            thread::sleep(deadline.remaining()?.min(POLL));
        }
    }

    fn output(&mut self) -> Result<String, Error> {
        // 仅在已确认 getent 退出后读管道。异常的大输出至多填满管道，然后触发超时。
        let mut output = String::new();
        let mut pipe = self.0.stdout.take().ok_or(Error::HostNotFound)?.take(MAX_OUTPUT + 1);
        // 多读一个字节以区分正好达上限和输出超限。
        pipe.read_to_string(&mut output)?;
        if output.len() as u64 > MAX_OUTPUT {
            return Err(Error::Other(Box::new(DnsFailure::LookupFailed)));
        }
        Ok(output)
    }
}

impl Drop for Lookup {
    fn drop(&mut self) {
        // 即使 try_wait 或读管道失败也要回收。已被等待的子进程不会收到新信号。
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
