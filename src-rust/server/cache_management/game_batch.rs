//! 现代安装账本只证明一次。每批单独锁住实际占用的下载分片并提交隔离日志。

use super::{
    Observation, Release, Source, State,
    clean::{Batch, observation},
    parallel::Report,
    release::{Anchor, Candidate, Journal, delete_batch},
};
use crate::server::{
    download::DownloadManager,
    game_install::service::{GameRelease, LockedGameRelease, Service},
};
use std::{io, time::Duration};

// 限制同时持有的正文、父目录、隔离槽和暂存日志描述符的数量。
const CHUNK: usize = 128;

type Services<'a> = (&'a DownloadManager, &'a Service);
type Selection<'a> = (&'a [usize], &'a Journal);
type Outcome = (usize, io::Result<bool>);

// 同一任务的分批授权复用同一根、保留期和日志租约。
struct GameLane<'a> {
    batch: &'a Batch,
    anchor: &'a Anchor,
    journal: &'a Journal,
    services: Services<'a>,
    period: Duration,
}

impl Batch {
    pub(super) fn release_game(
        &self,
        (indices, journal): Selection<'_>,
        (services, period): (Services<'_>, Duration),
        report: &mut Report<'_>,
    ) -> io::Result<()> {
        let anchor = self.snapshot.anchor_for(Source::GameInstall);
        let Some(anchor) = anchor else {
            return fail(indices, io::Error::other("缺少原扫描的游戏缓存身份"), report);
        };
        let lane = GameLane { batch: self, anchor, journal, services, period };
        lane.open_group(indices, report)
    }
}

impl GameLane<'_> {
    fn open_group(&self, indices: &[usize], report: &mut Report<'_>) -> io::Result<()> {
        let first = self.observation(indices[0]);
        let request = self.request(&first, indices[0]);
        // 区分开始前的账本失败和进度接收方错误，避免重复报送已处理的条目。
        let opened = self.services.1.with_cache_release_group(&self.anchor.root, &request, |group| Ok(self.run(indices, group, report)));
        match opened {
            Ok(reported) => reported,
            Err(error) => fail(indices, error, report),
        }
    }
    fn run(&self, indices: &[usize], group: Option<&GameRelease<'_>>, report: &mut Report<'_>) -> io::Result<()> {
        let Some(group) = group else {
            return self.legacy(indices, report);
        };
        // 每批结束就交付进度，但跨批不丢弃已验证的任务归属。
        indices.chunks(CHUNK).try_for_each(|chunk| self.chunk((chunk, group), report))
    }

    fn legacy(&self, indices: &[usize], report: &mut Report<'_>) -> io::Result<()> {
        // 旧安装不共享扫描证据；业务层已交还初次证明的锁，可以逐项重新获取。
        indices.iter().try_for_each(|&index| {
            let item = &self.batch.snapshot.items[index];
            report(index, self.batch.release(item, self.services, (self.period, Some(self.journal))))
        })
    }

    fn chunk(&self, (indices, group): (&[usize], &GameRelease<'_>), report: &mut Report<'_>) -> io::Result<()> {
        let observations: Vec<_> = indices.iter().map(|&index| self.observation(index)).collect();
        // 候选仍来自确认过的快照，不能把同任务内新发现的路径加入清单。
        let selection = indices.iter().zip(&observations);
        let requests: Vec<_> = selection.map(|(&index, item)| self.request(item, index)).collect();
        // 权限锁必须覆盖实际解绑，而不只是收集选中叶子。
        let result = group.lock_members(self.services.0, &requests, |locked| apply(self.journal, (indices, &requests), locked));
        match result {
            Ok(rows) => rows.into_iter().try_for_each(|(index, outcome)| report(index, outcome)),
            Err(error) => fail(indices, error, report),
        }
    }

    fn observation(&self, index: usize) -> Observation {
        // 调度只把单归属的同一安装任务交给本快路；多归属走原校验。
        let item = &self.batch.snapshot.items[index];
        observation(item, &item.claims[0])
    }

    fn request<'a>(&self, expected: &'a Observation, index: usize) -> Release<'a> {
        // 预览为安全的文件转为保留项时不能借同批确认放行。
        let retained = self.batch.retained && self.batch.snapshot.items[index].state == State::Retained;
        Release::new(expected, self.anchor, (self.period, retained, None))
    }
}

fn apply(
    journal: &Journal,
    (indices, requests): (&[usize], &[Release<'_>]),
    locked: &LockedGameRelease<'_, '_, '_>,
) -> io::Result<Vec<Outcome>> {
    let requests = indices.iter().copied().zip(requests);
    // 保留原正文句柄，直至已写入的隔离凭据和改名后印记都匹配。
    let (candidates, mut results) = collect(requests, |position, index, request| {
        locked.pin_leaf(position, |fresh, parent, held| Ok((index, request.batch_target(fresh, parent, held)?, held.try_clone()?)))
    });
    delete_batch(journal, candidates, &mut results)?;
    Ok(results)
}

fn collect<'a>(
    requests: impl ExactSizeIterator<Item = (usize, &'a Release<'a>)>,
    mut pin: impl FnMut(usize, usize, &'a Release<'a>) -> io::Result<Option<Candidate>>,
) -> (Vec<Candidate>, Vec<Outcome>) {
    let mut candidates = Vec::with_capacity(requests.len());
    let mut results = Vec::with_capacity(requests.len());
    for (position, (index, request)) in requests.enumerate() {
        // 已缺失的文件没有可确认的回收量，失败不剥夺其他独立候选的授权。
        let outcome = pin(position, index, request);
        if let Ok(Some(candidate)) = outcome {
            candidates.push(candidate);
            continue;
        }
        results.push((index, outcome.map(|_| false)));
    }
    (candidates, results)
}

fn fail(indices: &[usize], error: io::Error, report: &mut Report<'_>) -> io::Result<()> {
    let kind = error.kind();
    // 同一原因随组中每个条目交付，保留业务元数据和系统 errno 供回执分类。
    if let Some(issue) = crate::UiIssue::from_io(&error) {
        return report_failure(indices, report, || io::Error::new(kind, issue.clone()));
    }
    if let Some(errno) = error.raw_os_error() {
        return report_failure(indices, report, || io::Error::from_raw_os_error(errno));
    }
    // 普通错误只格式化一次；每份回执各自拥有要交付的诊断文字。
    let message = error.to_string();
    report_failure(indices, report, || io::Error::new(kind, message.clone()))
}

fn report_failure(indices: &[usize], report: &mut Report<'_>, failure: impl Fn() -> io::Error) -> io::Result<()> {
    // 组失败时没有可确认的逐项删除成功；仍交付每个选中的结果。
    indices.iter().try_for_each(|&index| report(index, Err(failure())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UiIssue;

    #[test]
    fn group_failure_preserves_details_and_stops_on_report_error() {
        let issue = UiIssue::new("cache.reason.fixture", "业务复核失败").param("task", "7".into());
        let error = io::Error::new(io::ErrorKind::WouldBlock, issue.clone());
        let mut allowed = [9, 3].into_iter();
        // 接收方中止后不能继续交付第三条，也不能重报已经交付的条目。
        let result = fail(&[9, 3, 8], error, &mut |index, outcome| {
            assert_eq!(allowed.next(), Some(index));
            let rejected = outcome.unwrap_err();
            assert_eq!(rejected.kind(), io::ErrorKind::WouldBlock);
            let detail = UiIssue::from_io(&rejected).unwrap();
            assert_eq!((detail.code, &detail.params), (issue.code, &issue.params));
            if index == 3 {
                return Err(io::Error::other("进度接收方中止"));
            }
            Ok(())
        });
        assert_eq!(allowed.next(), None);
        assert_eq!(result.unwrap_err().to_string(), "进度接收方中止");
    }
}
