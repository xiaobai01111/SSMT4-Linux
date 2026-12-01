//! 一个工人串行处理多个游戏；活跃样本只匹配当前令牌，不写入恢复账本。

use super::{Service, Summary, Worklist};
use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Stage {
    Scanning,
    Downloading,
    Rechecking,
    Writing,
    Verifying,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Progress {
    stage: Stage,
    // 下载使用冻结介质字节；扫描、复检、写入和最终校验按目标文件计数。
    completed: u64,
    total: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    current_file: String,
    #[serde(flatten)]
    read: Option<ReadBytes>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadBytes {
    file_bytes: u64,
    file_size: u64,
}

impl Worklist {
    pub(super) fn attach_progress(&self, summary: &mut Summary) {
        // 宿主重开、下一轮排队或终态提交后，旧计数都不是新操作的进度。
        if let Some((token, sample)) = &self.live
            && token == &summary.token
            && matches!(summary.phase.as_str(), "checking" | "applying")
        {
            summary.progress = Some(sample.clone());
        }
    }
}

type Counts = (u64, u64);

// 短文件可能一秒扫过数千个；只发布间隔结束后的下一次真实读数，不另起计时线程。
fn sample_due(next: &mut Instant) -> bool {
    let now = Instant::now();
    if now < *next {
        return false;
    }
    *next = now + Duration::from_millis(200);
    true
}

impl Service {
    pub(super) fn samples<'a>(&'a self, token: &'a str, stage: Stage) -> impl FnMut(Counts, &str, Option<Counts>) + 'a {
        let mut next = Instant::now();
        move |(completed, total), path, bytes: Option<Counts>| {
            // 首帧、末帧和写入文件名立即更新；下载器已有自己的采样窗口。
            if bytes.is_some() && completed < total && !sample_due(&mut next) {
                return;
            }
            // 观察者故障不产生发布许可；文件校验、结算仍由工作流程自行判断。
            // 单工人接下一项前会清空槽；同一项只复用路径缓冲，不逐块分配字符串。
            let Ok(mut state) = self.lock() else { return };
            let (_, sample) = state
                .external_updates
                .live
                .get_or_insert_with(|| (token.into(), Progress { stage, completed, total, current_file: String::new(), read: None }));
            sample.stage = stage;
            sample.completed = completed;
            sample.total = total;
            path.clone_into(&mut sample.current_file);
            sample.read = bytes.map(|(file_bytes, file_size)| ReadBytes { file_bytes, file_size });
        }
    }

    pub(super) fn file_samples<'a>(&'a self, token: &'a str, stage: Stage) -> impl FnMut(usize, usize, &str, u64, u64) + 'a {
        let mut sample = self.samples(token, stage);
        // 此处是本地文件大小而非目标包体积：旧版文件即使长度不同仍须核对预像。
        move |done, total, path, read, size| sample((done as u64, total as u64), path, Some((read, size)))
    }
}
