//! 与下载服务测试共用回环服务器，保存网络传输断言所需的最小状态。

use super::super::super::http_fixture::Fixture;
use super::super::{RangeResume, Representation, Sink};
use std::{fs, io};

pub(super) struct Server(Fixture);

impl Server {
    /// 和任务层测试复用同一故障场景与临时 CA。
    pub(super) fn start(scenario: &str) -> Self {
        Self(Fixture::new(scenario).expect("启动回环服务器"))
    }

    pub(super) fn http(&self, path: &str) -> String {
        self.0.url(0, path)
    }

    /// 第三个监听器使用同一 CA 签发但 SAN 不匹配的证书。
    pub(super) fn https(&self, path: &str, correct_name: bool) -> String {
        self.0.url(if correct_name { 1 } else { 2 }, path)
    }

    /// 根证书由对应服务器生成，进程默认信任库没有此根。
    pub(super) fn ca(&self) -> Vec<u8> {
        let ca = fs::read(self.0.path("ca.pem"));
        ca.expect("读取回环 CA")
    }

    /// 单元测试可以在正文屏障处检查线程取消，避免用定时等待猜测服务端阶段。
    pub(super) fn wait_for(&mut self, name: &str) {
        self.0.read_when_available(name).expect("等待回环服务");
    }

    /// 分段测试控制闸门和读取请求日志。
    pub(super) fn path(&self, name: &str) -> std::path::PathBuf {
        self.0.path(name)
    }

    /// 原子替换场景，以免服务端读到只写了一半的 JSON。
    pub(super) fn set_scenario(&self, scenario: &str) {
        let staged = fs::write(self.0.path("scenario.tmp"), scenario);
        staged.expect("写新场景");
        let renamed = fs::rename(self.0.path("scenario.tmp"), self.0.path("scenario.json"));
        renamed.expect("替换场景");
    }
}

/// 顺序写测试记录每个偏移及实际内容，不打开调用方最终文件。
#[derive(Default)]
pub(super) struct Bytes {
    pub(super) length: Option<u64>,
    pub(super) data: Vec<u8>,
    pub(super) chunks: Vec<(u64, u64)>,
    pub(super) restarts: usize,
    ranged: bool,
    pub(super) provide_resume: bool,
    identity: Option<Representation>,
}

impl Sink for Bytes {
    fn begin(&mut self, representation: &Representation) -> io::Result<()> {
        self.length = representation.length;
        self.identity = Some(representation.clone());
        self.ranged = representation.ranges;
        if self.ranged {
            self.data.resize(self.length.expect("区间响应总长度") as usize, 0);
        }
        Ok(())
    }

    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        if self.ranged {
            let end = offset + bytes.len() as u64;
            self.data[offset as usize..end as usize].copy_from_slice(bytes);
            self.chunks.push((offset, end));
        } else {
            assert_eq!(offset, self.data.len() as u64);
            self.data.extend(bytes);
        }
        Ok(())
    }

    fn restart(&mut self) -> io::Result<()> {
        self.restarts += 1;
        self.data.clear();
        self.chunks.clear();
        self.identity = None;
        Ok(())
    }

    fn resume(&self) -> Option<RangeResume> {
        if !self.provide_resume {
            return None;
        }
        let mut confirmed = self.chunks.clone();
        confirmed.sort_unstable();
        Some(RangeResume { representation: self.identity.clone()?, confirmed })
    }
}

/// 独立构造夹具定义的 A 数据，不能用任何传输输出作为预期。
pub(super) fn expected(length: usize) -> Vec<u8> {
    (0..length).map(|offset| ((offset * 31 + 7) % 251) as u8).collect()
}
