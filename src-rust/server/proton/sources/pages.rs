//! 每个仓库顺序翻页，独立的仓库可共享至多四个查询线程。
//! 分页失败只丢弃对应仓库的本次结果，由目录缓存决定是否回退。

use super::{
    endpoint::{Listing, Provider},
    gitlab,
    release::Published,
    remote::{Fetch, RELEASE_LIMIT},
};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    io,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

// 对自定义仓库同样限制并发度，避免来源数量直接决定网络连接数。
const WORKERS: usize = 4;
pub(super) type Listings<'a> = HashMap<&'a Listing, io::Result<Vec<Published>>>;

pub(super) fn fetch_all<'a>(requests: HashSet<&'a Listing>, fetch: &Fetch<'_>) -> io::Result<Listings<'a>> {
    let requests: Vec<_> = requests.into_iter().collect();
    let next = AtomicUsize::new(0);
    // 线程只用计数器分派地址，各网络请求独立完成，查询慢的仓库不会占住队列。
    let pending = || requests.get(next.fetch_add(1, Ordering::Relaxed)).copied();
    let collect = || std::iter::from_fn(pending).map(|request| (request, read_pages(request, fetch))).collect::<Vec<_>>();
    // 各线程持有自己的结果，网络请求和反序列化都无需对共享容器加锁。
    let finished = thread::scope(|scope| {
        let workers = (0..requests.len().min(WORKERS))
            .map(|_| thread::Builder::new().spawn_scoped(scope, collect))
            .collect::<io::Result<Vec<_>>>()?;
        let results = workers.into_iter().map(thread::ScopedJoinHandle::join);
        results.collect::<thread::Result<Vec<_>>>().map_err(|_| io::Error::other("Proton 来源查询线程异常退出"))
    })?;
    Ok(finished.into_iter().flatten().collect())
}

pub(super) fn read_pages(listing: &Listing, fetch: &Fetch<'_>) -> io::Result<Vec<Published>> {
    let mut pages = Pages::default();
    for page in 1_u64.. {
        // listing URL 已含每页数量，在其基础上只改变页码。
        let mut url = listing.url.clone();
        url.query_pairs_mut().append_pair("page", &page.to_string());
        let response = fetch(&url, RELEASE_LIMIT)?;
        let batch = parse_page(listing.provider, &response.body)?;
        if !pages.merge(batch) || response.last_page {
            break;
        }
    }
    Ok(pages.releases)
}

#[derive(Default)]
struct Pages {
    releases: Vec<Published>,
    // 按上游返回顺序展示，索引只用于处理跨页重复的 ID。
    positions: HashMap<u64, usize>,
}

impl Pages {
    fn merge(&mut self, batch: Vec<Published>) -> bool {
        // 读到空页或重复页即结束，兼容忽略分页参数的上游实例。
        let has_new = batch.iter().any(|release| !self.positions.contains_key(&release.id));
        if !has_new {
            return false;
        }
        for release in batch {
            self.insert(release);
        }
        true
    }

    fn insert(&mut self, release: Published) {
        // 翻页期间发布变动会造成重叠，保留首次出现的位置并更新元数据。
        match self.positions.entry(release.id) {
            Entry::Occupied(index) => self.releases[*index.get()] = release,
            Entry::Vacant(index) => {
                index.insert(self.releases.len());
                self.releases.push(release);
            }
        }
    }
}

// GitLab 发布通过附件链接给出二进制包，先统一字段再处理分页重叠。
fn parse_page(provider: Provider, body: &[u8]) -> io::Result<Vec<Published>> {
    if provider == Provider::Gitlab {
        return gitlab::parse_releases(body);
    }
    serde_json::from_slice(body).map_err(io::Error::other)
}
