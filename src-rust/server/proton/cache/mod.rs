//! 清单与已解析链接作为同一行提交；
//! 缓存过期不抹除可供离线展示和历史归属判断的快照。

mod storage;

use super::{
    database,
    kind::Kind,
    model::{Family, Release},
    sources,
};
use crate::server::{
    filesystem::{UserDirs, locations},
    resource_updater::Store,
    task_cache,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
};
use time::OffsetDateTime;

use storage::Stored;
pub(in crate::server) use storage::migrate_catalogs;

pub(super) const DAY: i64 = 24 * 60 * 60;
const RETRY: i64 = 5 * 60;

// 旧 JSON 和数据库共用这个负载，迁移只改变存放位置，不改变家族或链接的身份。
#[derive(Deserialize, Serialize)]
struct Entry<T> {
    fetched_at: i64,
    lifetime: i64,
    payload: T,
}

impl<T> Entry<T> {
    fn new(payload: T, lifetime: i64) -> Self {
        Self { fetched_at: OffsetDateTime::now_utc().unix_timestamp(), lifetime, payload }
    }

    fn fresh(&self, now: i64) -> bool {
        // 回拨的时钟不能延长下载链接的寿命。
        (0..self.lifetime).contains(&now.saturating_sub(self.fetched_at))
    }
}

// 指纹界定整个快照所属的来源；只要它改变，独立链接即使尚未到期也不可用。
#[derive(Deserialize, Serialize)]
struct Snapshot {
    fingerprint: String,
    catalog: Option<Entry<Vec<Family>>>,
    links: HashMap<String, Entry<Release>>,
}

pub(super) struct Cache {
    // 同一查询使用固定的来源原文和架构，写入前再与活动清单核对。
    pub sources: Vec<u8>,
    pub arch: String,
    saved: Stored,
    kind: Kind,
    // 每类独立串行回源；等待上游期间只持文件锁和布局租约，不占用 SQLite 写事务。
    _lock: File,
    _layout: File,
    manifest: String,
}

fn fingerprint(sources: &[u8], arch: &str) -> String {
    // 同一来源按当前架构筛选不同附件，两者都必须参与指纹。
    let mut hash = Sha256::new();
    hash.update(b"proton-native-v1\0");
    hash.update(arch);
    hash.update(b"\0");
    hash.update(sources);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(64);
    for byte in hash.finalize() {
        text.push(HEX[usize::from(byte >> 4)] as char);
        text.push(HEX[usize::from(byte & 15)] as char);
    }
    text
}

// 锁与 SQLite 使用同一活动配置根；
// 清理下载目录不能拆散对同一缓存行的串行保护。
fn lock_kind(kind: Kind) -> io::Result<File> {
    let dirs = UserDirs::current()?;
    let locks = task_cache::child(&dirs.open_config_root()?, ".catalog-locks".as_ref())?;
    let lock = task_cache::child(&locks, kind.directory().as_ref())?;
    lock.lock()?;
    Ok(lock)
}

fn families(snapshot: &Snapshot) -> &[Family] {
    snapshot.catalog.as_ref().map_or(&[], |entry| entry.payload.as_slice())
}

fn unique_family<'a>(families: &'a [Family], id: &str) -> Option<&'a str> {
    // 历史收据只接受一个精确命中；同一家族中的重复条目也不是唯一凭据。
    let mut matches = families.iter().flat_map(|f| f.versions.iter().filter(move |v| v.id == id).map(move |_| f.id.as_str()));
    let candidate = matches.next()?;
    (matches.next().is_none() && sources::valid_source_id(candidate)).then_some(candidate)
}

pub(super) fn cached_family(kind: Kind, id: &str) -> io::Result<Option<String>> {
    // 历史归属不取网络锁、不要求缓存仍新鲜，也不在这里查询上游。
    let _layout = locations::storage_session(false)?;
    let saved = Stored::load(&mut database()?, kind)?;
    Ok(saved.and_then(|s| unique_family(families(&s.snapshot), id).map(str::to_owned)))
}

fn failed_versions(families: &[Family]) -> HashSet<&str> {
    families.iter().filter(|f| f.error.is_some()).flat_map(|f| f.versions.iter().map(|v| v.id.as_str())).collect()
}

impl Snapshot {
    fn expire_links(&mut self, families: &[Family], complete: bool) {
        if complete {
            self.links.clear();
        } else if !self.links.is_empty() {
            // 保留失败来源的独立链接和原始获取时间，不把失败当成续期。
            let keep = failed_versions(families);
            self.links.retain(|id, _| keep.contains(id.as_str()));
        }
    }
}

impl Cache {
    pub fn for_sources(kind: Kind) -> io::Result<Self> {
        let layout = locations::writer_session()?;
        if crate::development_resources().is_none() {
            // 数据根不可用时不在独立配置盘留下该次目录锁。
            UserDirs::current()?.open_data_dir()?;
        }
        let lock = lock_kind(kind)?;
        let manifest = format!("{}/sources.toml", kind.config());
        let store = Store::for_user()?;
        let sources = store.contents(&manifest)?;
        let arch = rustix::system::uname().machine().to_string_lossy().into_owned();
        let fingerprint = fingerprint(&sources, &arch);
        // 释放资源根锁后再检查旧缓存，避免旧进程持旧缓存锁并等待资源根。
        let saved = Stored::load(&mut store.into_database(), kind)?
            .filter(|row| row.snapshot.fingerprint == fingerprint)
            .unwrap_or_else(|| Stored { snapshot: Snapshot { fingerprint, catalog: None, links: HashMap::new() }, expires_at: 0 });
        Ok(Self { saved, kind, _lock: lock, _layout: layout, manifest, sources, arch })
    }

    // 到期后必须回源；只有失败的刷新可以沿用原快照，读取不延长过期时间。
    pub fn take_catalog(&mut self, stale: bool) -> Option<Vec<Family>> {
        let entry = self.saved.snapshot.catalog.as_mut()?;
        let fresh = || {
            // SQLite 到期时间是上界，清单部分失败时仍使用更短的重查间隔。
            let now = OffsetDateTime::now_utc().unix_timestamp();
            now < self.saved.expires_at && entry.fresh(now)
        };
        (stale || fresh()).then(|| std::mem::take(&mut entry.payload))
    }

    pub fn active_families_mut(&mut self, now: i64) -> &mut [Family] {
        // 清单中可安装附件还要按其来源最后成功的时间判断，不能用重试时间续期。
        if now >= self.saved.expires_at {
            return &mut [];
        }
        self.saved.snapshot.catalog.as_mut().map_or(&mut [], |entry| entry.payload.as_mut_slice())
    }

    // 安装只复用仍在有效期内且来源配置一致的链接。
    pub fn take_link(&mut self, id: &str) -> Option<Release> {
        let entry = self.saved.snapshot.links.remove(id)?;
        if !entry.fresh(OffsetDateTime::now_utc().unix_timestamp()) {
            return None;
        }
        let mut release = entry.payload;
        if release.info.family_id.is_none() {
            release.info.family_id =
                sources::release_family(id).or_else(|| unique_family(families(&self.saved.snapshot), id)).map(str::to_owned);
        }
        Some(release)
    }

    pub fn save_catalog(&mut self, families: Vec<Family>) -> io::Result<Vec<Family>> {
        let complete = families.iter().all(|f| f.error.is_none());
        let mut entry = Entry::new(families, if complete { DAY } else { RETRY });
        // 补查成功不能给跳过的仓库续期；
        // 最早到期的成功来源决定下次检查时间。
        for at in entry.payload.iter().filter(|f| f.error.is_none()).filter_map(|f| f.fetched_at) {
            entry.lifetime = entry.lifetime.min(at.saturating_add(DAY).saturating_sub(entry.fetched_at));
        }
        self.saved.expires_at = entry.fetched_at.saturating_add(DAY);
        self.saved.snapshot.expire_links(&entry.payload, complete);
        self.saved.snapshot.catalog = Some(entry);
        // 只有 SQLite 提交后才交付版本列表；部分来源失败仍按五分钟重查。
        self.persist()?;
        Ok(self.saved.snapshot.catalog.take().expect("刚保存的清单").payload)
    }

    pub fn save_link(&mut self, id: &str, release: Release) -> io::Result<Release> {
        let entry = Entry::new(release, DAY);
        // 独立链接有自己的寿命；写入它不能续期已经保存的整份清单。
        if self.saved.snapshot.catalog.is_none() {
            self.saved.expires_at = entry.fetched_at.saturating_add(DAY);
        }
        self.saved.snapshot.links.insert(id.to_owned(), entry);
        self.persist()?;
        let saved = self.saved.snapshot.links.remove(id).expect("刚保存的链接");
        Ok(saved.payload)
    }

    fn persist(&self) -> io::Result<()> {
        // 用户可能在耗时的网络查询期间编辑了模板，写入前再次核对来源。
        let mut active = Store::for_user()?;
        if active.contents(&self.manifest)? != self.sources {
            return Err(io::Error::other("资源来源已更改，请刷新列表"));
        }
        self.saved.upsert(active.database_mut(), self.kind, true).map_err(io::Error::other)
    }
}
