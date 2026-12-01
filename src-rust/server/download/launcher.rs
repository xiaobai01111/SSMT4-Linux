//! 启动器安装包只能下载一份已知正文；签名跳转不能用于分片或续传。

use super::{DownloadError, DownloadManager, DownloadSpec, TaskId, game_members::Submitter, invalid};
use std::{fs::File, io};

pub(super) fn check(spec: &DownloadSpec) -> io::Result<()> {
    if !spec.launcher_installer {
        return Ok(());
    }
    // 恢复亦从持久请求验证这些约束，不依赖首次调用时的类型。
    let single = matches!(spec.sources.as_slice(), [url] if url.starts_with("https://"));
    let proof = (spec.expected_length, spec.sha256.as_ref(), spec.chunks.as_ref(), spec.connections);
    if single && matches!(proof, (Some(1..), Some(_), None, Some(1))) {
        return Ok(());
    }
    Err(invalid("启动器安装包必须使用单连接 HTTPS 和可信的长度与 SHA-256"))
}

impl DownloadManager {
    /// 固定业务方创建的父目录，下载执行器不会追随后来替换的路径。
    pub(crate) fn submit_launcher_installer(&self, mut spec: DownloadSpec, id: TaskId, parent: &File) -> Result<TaskId, DownloadError> {
        spec.launcher_installer = true;
        self.scheduler.submit(spec, Submitter::Launcher(id, parent))
    }

    #[cfg(test)]
    pub(crate) fn with_test_ca_at(root: &std::path::Path, pem: &[u8]) -> Result<Self, DownloadError> {
        use super::{Limits, persistence::Store, service_lock::ServiceLock, transport::Client};
        // 仅隔离服务信任夹具证书；重启测试沿用同一份生产格式的传输回执。
        let directory = File::open(root)?;
        let lock = ServiceLock::acquire(&directory)?;
        let client = Client::with_ca(pem).map_err(DownloadError::from)?;
        Self::with_store(client, (Limits::default(), Store::durable(root, lock, None)?))
    }
}
