//! 远程目录和已校验的安装链接共用数据库快照，目录回执只向界面公开展示字段。
//! 缓存按活动配置区分，刷新失败时可以沿用同一份来源配置的上次结果。

pub(super) use super::model::Release;
use super::{
    cache::{Cache, DAY},
    kind::Kind,
    model::Family,
    sources,
};
use std::{
    collections::{HashMap, HashSet},
    io,
};
use time::OffsetDateTime;

/// IPC 身份也是旧版安装的叶名，不得接受路径；新版最终目录来自冻结的家族和标签。
pub(super) fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

// 旧任务及收据不必重新访问网络。规范 ID 自证来源，否则仅接受一条精确缓存命中。
pub(super) fn family_id(kind: Kind, id: &str) -> Option<String> {
    if let Some(family) = sources::release_family(id) {
        return Some(family.to_owned());
    }
    super::cache::cached_family(kind, id).ok()?
}

pub(super) fn is_source(kind: Kind, family: &str) -> bool {
    // 已安装登记仍可靠磁盘判型，兼容分类文件缺失不影响卸载。
    matches!(source_policy(kind, family), Ok(Some(false)))
}

pub(super) fn source_policy(kind: Kind, family: &str) -> io::Result<Option<bool>> {
    // 冻结任务可以离线恢复；但已登记来源的分类错误不能当作二进制授权。
    let path = kind.source();
    let config = crate::server::resource_updater::Store::for_user()
        .and_then(|store| store.contents(path))
        .and_then(|data| sources::Config::load(&data));
    let Ok(config) = config else { return Ok(None) };
    config.listed_policy(family)
}

impl Family {
    fn merge(&mut self, previous: Option<Self>, now: i64) {
        // 成功时间属于单个来源，部分失败时仅沿用该来源上次成功的版本及时间。
        if self.error.is_none() {
            self.fetched_at = Some(now);
        } else if let Some(old) = previous {
            self.versions = old.versions;
            self.fetched_at = old.fetched_at;
        }
    }

    fn set_policy(&mut self, policy: Result<bool, String>) {
        self.installable = policy.unwrap_or_else(|error| {
            self.error = Some(error);
            false
        });
    }

    fn listed(&mut self, id: &str) -> Option<Release> {
        let index = self.versions.iter().position(|v| v.id == id)?;
        // 未查到完整链接时不能移走清单条目：随后保存解析结果时仍要保留整份清单。
        self.versions[index].download.as_ref()?.checksum.as_ref()?;
        let mut version = self.versions.swap_remove(index);
        version.family_id = Some(std::mem::take(&mut self.id));
        version.into_release()
    }
}

fn offline(mut previous: Vec<Family>, error: io::Error) -> io::Result<Vec<Family>> {
    if previous.is_empty() {
        return Err(error);
    }
    // 整份清单都不可用时保留上次结果；调用方不应将错误续期为新的成功快照。
    for family in &mut previous {
        family.error = Some(error.to_string());
    }
    Ok(previous)
}

fn reusable(cache: &mut Cache, force: bool, now: i64) -> HashSet<String> {
    if force {
        return HashSet::new();
    }
    // 只复用来源自己的成功记录，SQLite 整行到期或配置指纹改变时会得到空集合。
    cache
        .active_families_mut(now)
        .iter()
        .filter(|family| family.error.is_none() && family.fetched_at.is_some_and(|at| (0..DAY).contains(&now.saturating_sub(at))))
        .map(|family| family.id.clone())
        .collect()
}

fn update(cache: &mut Cache, force: bool) -> io::Result<Vec<Family>> {
    let fresh = reusable(cache, force, OffsetDateTime::now_utc().unix_timestamp());
    let previous = cache.take_catalog(true).unwrap_or_default();
    let mut families = match sources::list(&cache.sources, &cache.arch, &fresh) {
        Ok(families) => families,
        Err(error) => return offline(previous, error),
    };
    let mut previous: HashMap<_, _> = previous.into_iter().map(|f| (f.id.clone(), f)).collect();
    let now = OffsetDateTime::now_utc().unix_timestamp();
    for family in &mut families {
        let old = previous.remove(&family.id);
        if fresh.contains(&family.id) {
            *family = old.expect("复用的来源来自上次快照");
        } else {
            family.merge(old, now);
        }
    }
    cache.save_catalog(families)
}

pub(super) fn releases(kind: Kind, force: bool) -> io::Result<Vec<Family>> {
    let mut cache = Cache::for_sources(kind)?;
    let saved = if force { None } else { cache.take_catalog(false) };
    let mut families = match saved {
        Some(families) => families,
        None => update(&mut cache, force)?,
    };
    // 新旧目录都可展示；失效的 API 不再允许用旧的完整链接签发新任务。
    annotate(&cache.sources, &mut families);
    // 下载地址留在原生进程，桌面页面只能提交版本标识。
    for item in families.iter_mut().flat_map(|family| &mut family.versions) {
        item.download = None;
    }
    Ok(families)
}

// 旧 catalog 没有 installable。不能为了补注触发一次远程刷新，也不能信过期的类型。
fn annotate(data: &[u8], families: &mut [Family]) {
    let config = sources::Config::load(data);
    for family in families {
        let policy =
            config.as_ref().map_err(ToString::to_string).and_then(|config| config.downloadable(&family.id).map_err(|e| e.to_string()));
        family.set_policy(policy);
    }
}

// 独立链接已过期时，仍可尝试使用最近一次清单里完整的安装信息。
fn listed_link(cache: &mut Cache, id: &str) -> io::Result<Option<Release>> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    // 混合快照的有效期按每个来源上次成功获取的时间判断。
    let fresh =
        cache.active_families_mut(now).iter_mut().filter(|f| f.fetched_at.is_some_and(|at| (0..DAY).contains(&now.saturating_sub(at))));
    let mut matches = fresh.filter_map(|family| family.listed(id));
    let first = matches.next();
    if matches.next().is_some() {
        return Err(io::Error::other("缓存中多个来源包含同一附件标识，请刷新列表"));
    }
    Ok(first)
}

/// 优先复用缓存中已解析的链接，缺少校验摘要时才向上游请求详情。
pub(super) fn resolve(kind: Kind, id: &str) -> io::Result<Release> {
    let mut cache = Cache::for_sources(kind)?;
    if let Some(saved) = cache.take_link(id) {
        return cached_release(&cache, saved, id);
    }
    if let Some(listed) = listed_link(&mut cache, id)? {
        return cached_release(&cache, listed, id);
    }
    // 缓存缺少完整摘要时，按发布 ID 重新确认附件并解析校验文件。
    let resolved = validate(sources::resolve(&cache.sources, &cache.arch, id)?, id)?;
    cache.save_link(id, resolved)
}

// 缓存命中也必须经过原生源码策略，不能通过 CLI 绕过界面的禁用状态。
fn cached_release(cache: &Cache, release: Release, id: &str) -> io::Result<Release> {
    // 先核实历史快照中确有标签和所选附件，再判断当前允许的请求范围。
    let release = validate(release, id)?;
    let family = release.info.family_id.as_deref().ok_or_else(|| io::Error::other("无法确认缓存附件来源，请刷新远程列表"))?;
    if sources::release_family(id).is_some_and(|expected| expected != family) {
        return Err(io::Error::other("缓存附件标识与来源不一致，请刷新远程列表"));
    }
    sources::require_binary(sources::Config::load(&cache.sources)?.downloadable(family)?)?;
    Ok(release)
}

fn validate(release: Release, id: &str) -> io::Result<Release> {
    // 来源定义可能在两次点击之间更新，不能将响应中的另一版本发布到该名字。
    if release.info.id != id || release.info.size == 0 {
        return Err(io::Error::other("上游附件已变化，请刷新远程列表"));
    }
    // 只有恢复历史任务或搬移旧收据时才允许补展示字段，不能为新附件猜家族或标签。
    if release.info.source.is_empty() || release.info.version.is_empty() {
        return Err(io::Error::other("附件的家族名称和版本标签不能为空"));
    }
    Ok(release)
}
