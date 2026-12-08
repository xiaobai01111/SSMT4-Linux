//! 下载和维护测试使用真实下载宿主及旧档案分页入口。
use super::{Home, Result};
use anyhow::Context;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    process::{Child, Stdio},
    time::Duration,
};

pub(super) struct Host {
    child: Child,
    socket: String,
}

impl Host {
    pub(super) fn start(h: &Home) -> Result<Self> {
        let child = h.command().arg("download-center-host").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let mut host = Self { child, socket: String::new() };
        let mut ready = String::new();
        // 首行必须由已就绪的实际套接字回报，不能猜测 socket 路径。
        let stdout = host.child.stdout.take().ok_or("下载宿主没有 stdout")?;
        BufReader::new(stdout).read_line(&mut ready)?;
        let info: Value = serde_json::from_str(&ready)?;
        host.socket = info["socket"].as_str().ok_or("下载宿主未报告套接字")?.to_owned();
        Ok(host)
    }

    pub(super) fn call(&self, request: &Value) -> Result<Value> {
        let mut stream = UnixStream::connect(&self.socket)?;
        // 请求未返回时让用例失败，不让坏宿主阻塞整目标。
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        serde_json::to_writer(&mut stream, request)?;
        stream.write_all(b"\n")?;
        // 半关闭只结束请求，不关闭读端；必须收到宿主实际返回的一整行。
        stream.shutdown(Shutdown::Write)?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        let mut reply: Value = serde_json::from_str(&line)?;
        let value = reply.as_object_mut().and_then(|fields| fields.remove("value"));
        value.ok_or_else(|| format!("下载宿主未返回结果：{reply}").into())
    }

    pub(super) fn shutdown(mut self) -> Result {
        // 明确关闭 stdin，让宿主结清后退出；Drop 仅防止断言失败遗留进程。
        drop(self.child.stdin.take());
        assert!(self.child.wait()?.success());
        Ok(())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// 按旧回执游标分页，同一任务的身份不作为分页序号。
pub(super) fn archive(h: &Home) -> Result<Vec<Value>> {
    let mut page = h.json(&["ui-metadata", "history"])?;
    let mut rows = Vec::new();
    loop {
        rows.append(page["rows"].as_array_mut().context("分页回执缺少历史条目")?);
        let Some(next) = page["nextCursor"].as_str() else { break };
        assert_eq!(rows.last().context("提供游标时至少有一条历史")?["cursor"], next);
        page = h.json(&["ui-metadata", "history", next])?;
    }
    // 跨页边界也要求严格递减，而非只检查每一页内部的顺序。
    assert!(rows.windows(2).all(|pair| {
        let seq = |r: &Value| r["cursor"].as_str().expect("游标必须为字符串").parse::<i64>().expect("游标必须是 64 位整数");
        seq(&pair[0]) > seq(&pair[1])
    }));
    Ok(rows)
}
