//! 校验正式发布与原计划/校验索引的精确字节，不从当前游戏本体重建摘要。
//! 原卷、任务根、本体、收据和外置原件父目录均须与登记的代次相符。
//! 读取端只存已登记且校验通过的原字节；缺失与冲突仍保留活动现场。
use super::{CACHE, invalid, storage};
use crate::server::{
    database::first_column,
    game_install::{
        deploy,
        manifest::{self, Plan},
        registry::{self, Installed},
        uninstall::{self, RecoverySite, Volume, evidence, evidence_error, is_evidence_error},
        verification,
    },
    metadata::{self, Item, Snapshot},
    task_cache,
};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Seek},
    os::unix::fs::MetadataExt,
    path::Path,
};

mod restore;
mod witness;
pub(crate) use restore::{preflight, preflight_write, publish, restore, resumable, same_site_after_renumbering};

pub(crate) const KIND: &str = "installed-game";
const PLAN: &str = "plan.json";
const INDEX: &str = "integrity.jsonl";
const CACHE_DIRECTORY: &str = "dataRecovery.reason.gameCacheDirectory";
const CATALOG_DIGEST: &str = "dataRecovery.reason.gameCatalogDigest";
const ORIGINAL_STAGING: &str = "dataRecovery.reason.gameOriginalStaging";
const ORIGINAL_REGISTRATION: &str = "dataRecovery.reason.gameOriginalRegistration";

// 恢复 v1 载荷引用内容寻址对象；路径只能由当前游戏布局导出。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Blob {
    #[serde(rename = "objectSha256")]
    digest: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    format_version: u32,
    receipt: Installed,
    launcher: Option<String>,
    // 恢复自选 G: 入口时同样禁止套用后来发布的前置启动器；旧档未作此选择。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    receipt_entry_only: bool,
    binding: Vec<u8>,
    marker: [u64; 4],
    plan: Blob,
    integrity: Option<Blob>,
    external_plan: bool,
    external_index: bool,
    // 物理身份的四个数值来自登记时打开的描述符，不是绝对路径。
    cache: Option<[u64; 4]>,
}

pub(in crate::server::game_install) fn key(game: &str, id: i64) -> String {
    format!("{game}/{id}")
}

impl Record {
    // 保持计划在前。没有完整性索引的旧安装只保护已登记的计划。
    fn blobs(&self) -> impl Iterator<Item = (&Blob, bool, &'static str)> {
        [(Some(&self.plan), self.external_plan, PLAN), (self.integrity.as_ref(), self.external_index, INDEX)]
            .into_iter()
            .filter_map(|(blob, external, leaf)| blob.map(|b| (b, external, leaf)))
    }
}

fn cache_parent(root: &File) -> io::Result<File> {
    // 使用同一描述符检测目录权限和随后打开的叶子；不跟随同名链接。
    let wrap = evidence_error(CACHE_DIRECTORY);
    let cache = task_cache::local_child(root, CACHE.as_ref()).map_err(&wrap)?;
    let stat = cache.metadata().map_err(wrap)?;
    if stat.uid() != rustix::process::geteuid().as_raw() || stat.mode() & 0o022 != 0 {
        return Err(evidence(CACHE_DIRECTORY));
    }
    Ok(cache)
}

#[derive(Debug, thiserror::Error)]
#[error("冻结计划的介质地址可能含凭据，需重新配置；未归档原件")]
struct PrivatePlan;

// 计划原件不能清洗后替换，否则无法再凭发布收据认证原始字节。
pub(in crate::server::game_install) fn secret_urls(plan: &Plan) -> io::Result<()> {
    plan.assets.iter().flat_map(|asset| &asset.urls).try_for_each(|text| check_url(text))
}

fn check_url(text: &str) -> io::Result<()> {
    let url = url::Url::parse(text).map_err(|_| invalid("冻结计划的介质地址格式不受支持"))?;
    // 查询参数可能含未知名称的凭据，删除字段又会破坏原件的摘要。
    let has_credentials = !url.username().is_empty() || url.password().is_some();
    let has_private_parameters = url.query().is_some() || url.fragment().is_some();
    if !has_credentials && !has_private_parameters {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, PrivatePlan))
}

fn plan_matches(plan: &Plan, row: &Installed) -> io::Result<()> {
    // 正文不需要重新扫描；冻结计划必须仍属于回执登记的同一发布。
    let entry_matches = row.entry == plan.entry || row.prefix_entry().is_some_and(|path| plan.install.prefix_entry() == Some(path));
    if !entry_matches
        || (&plan.game_id, &plan.folder, &plan.channel, &plan.quality, &plan.version)
            != (&row.game_id, &row.folder, &row.channel, &row.quality, &row.version)
    {
        return Err(invalid("原冻结计划不属于此安装"));
    }
    secret_urls(plan)
}

// 内联 BLOB 与外置文件走同一份流式摘要验证，不以其路径或尺寸作为信任依据。
fn original(db: &Connection, cache: Option<&File>, (id, leaf, digest, external): (i64, &str, &str, bool)) -> io::Result<File> {
    let mut file = if external {
        external_original(cache.ok_or_else(|| invalid("缺少原校验父目录"))?, leaf)?
    } else {
        sqlite_original(db, id, leaf)?
    };
    verify_bytes(&mut file, digest)?;
    Ok(file)
}

fn external_original(root: &File, leaf: &str) -> io::Result<File> {
    // 仅真正丢失才进入补回流程，链接、权限或其他读取问题仍沿原错误传播。
    let file = deploy::regular(root, Path::new(leaf)).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            return io::Error::new(error.kind(), format!("外置原件 {leaf} 已丢失"));
        }
        error
    })?;
    if file.metadata()?.len() > verification::LIMIT {
        return Err(invalid("外置安装原件超出读取限额"));
    }
    Ok(file)
}

fn sqlite_original(db: &Connection, id: i64, leaf: &str) -> io::Result<File> {
    // 不把大 BLOB 整份装进内存；临时描述符用于同一套文件校验和流式归档。
    let column = if leaf == PLAN { "plan_bytes" } else { "integrity_bytes" };
    let mut blob = db.blob_open("main", "game_installed_metadata", column, id, true).map_err(io::Error::other)?;
    let mut file = tempfile::tempfile()?;
    io::copy(&mut blob, &mut file)?;
    file.rewind()?;
    Ok(file)
}

fn verify_bytes(file: &mut File, digest: &str) -> io::Result<()> {
    let len = storage::length(file)?;
    storage::checked_copy((file, digest), len, io::sink())?;
    file.rewind()
}

fn completion(db: &Connection, row: &Installed) -> io::Result<bool> {
    registry::installation_completed(db, row.job_id, &row.game_id)
}

fn removal(db: &Connection, id: i64) -> io::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM game_removals WHERE job_id=?1)", [id], first_column).map_err(io::Error::other)
}

struct Captured {
    value: Value,
    files: Vec<(String, File)>,
    row: Installed,
}

impl Captured {
    fn stash(self, snapshot: &mut Snapshot, key: String, archive_ready: bool) {
        // 能读到原件不等于可独立归档；另验未结任务后才标记归档能力。
        if archive_ready {
            snapshot.game_archive_ready.insert(key.clone());
        }
        snapshot.blobs.extend(self.files);
        snapshot.items.push(Item { kind: KIND.into(), key, value: self.value });
    }
}

// 这里只借用同一发布事务或只读快照；档案存储不会反取游戏锁。
struct Source<'a> {
    data: &'a Path,
    db: &'a Connection,
}

fn observe(source: &Source<'_>, row: Installed, known_plan: Option<&Plan>) -> io::Result<Captured> {
    let (record, cache) = record(source, row)?;
    let mut files = Vec::with_capacity(usize::from(record.integrity.is_some()) + 1);
    // 仅外置原件需要父目录；内联原件不从活动树查找或重建。
    for (blob, external, leaf) in record.blobs() {
        let mut file = original(source.db, cache.as_ref(), (record.receipt.job_id, leaf, &blob.digest, external))?;
        check_original(&mut file, (leaf, &blob.digest), (&record.receipt, known_plan))?;
        files.push((blob.digest.clone(), file));
    }
    Ok(Captured { value: serde_json::to_value(&record)?, files, row: record.receipt })
}

struct Registration {
    launcher: Option<String>,
    receipt_entry_only: bool,
    integrity: Option<String>,
    external_plan: bool,
    external_index: bool,
    cache_id: Option<[u8; 16]>,
}

impl Registration {
    fn cache(&self, root: &File, (volume, relocated): (&Volume<'_>, bool)) -> io::Result<Option<File>> {
        // 内联原件仅由数据库提供，不能因为存在同名目录就切换到外置来源。
        if !self.external_plan && !self.external_index {
            return Ok(None);
        }
        let cache = cache_parent(root)?;
        // 只有已核实的搬迁副本才不沿用原卷的缓存身份。
        if relocated {
            return Ok(Some(cache));
        }
        let id = self.cache_id.ok_or_else(|| evidence(CACHE_DIRECTORY))?;
        if !volume.matches_packed(&cache, id)? {
            return Err(evidence(CACHE_DIRECTORY));
        }
        Ok(Some(cache))
    }
}

fn registration(db: &Connection, job: i64) -> io::Result<Registration> {
    type Evidence = (Option<String>, bool, Option<String>, Option<String>, bool, bool, bool, Option<[u8; 16]>);
    // 摘要在两个表分别登记。比较发生在 SQL 快照内，不接受只修改其中一表。
    let fields: Option<Evidence> = db
        .query_row(
            "SELECT i.required_launcher,i.prefix_launcher IS 'null',i.integrity_sha256,m.stage_name,
            m.plan_path IS NOT NULL,m.integrity_path IS NOT NULL,
            m.plan_sha256=i.plan_sha256 AND m.integrity_sha256 IS i.integrity_sha256,m.cache_id
         FROM game_installations i JOIN game_installed_metadata m USING(job_id) WHERE i.job_id=?1",
            [job],
            |r| r.try_into(),
        )
        .optional()
        .map_err(io::Error::other)?;
    let (launcher, receipt_entry_only, integrity, stage, external_plan, external_index, matches, cache_id) =
        fields.ok_or_else(|| evidence(ORIGINAL_REGISTRATION))?;
    if !matches {
        return Err(evidence(CATALOG_DIGEST));
    }
    if stage.is_some() {
        return Err(evidence(ORIGINAL_STAGING));
    }
    launcher.as_deref().map(manifest::validate_path).transpose()?;
    Ok(Registration { launcher, receipt_entry_only, integrity, external_plan, external_index, cache_id })
}

fn record(source: &Source<'_>, row: Installed) -> io::Result<(Record, Option<File>)> {
    // 已验证的完成凭据与元数据必须来自同一读事务；缺任一关联不重新登记。
    if !completion(source.db, &row)? {
        return Err(invalid("游戏没有已结发布证据，未重新登记"));
    }
    let registration = registration(source.db, row.job_id)?;
    let site = RecoverySite::open(source.data, &row)?;
    let (volume, binding, relocated) = site.registered((source.data, source.db))?;
    let marker = site.marker()?;
    let cache = registration.cache(site.root(), (&volume, relocated))?;
    // 载荷只记录固定描述符读出的身份；恢复时从当前有效布局重新计算路径。
    let record = Record {
        format_version: 1,
        plan: Blob { digest: row.plan_sha256.clone() },
        receipt: row,
        launcher: registration.launcher,
        receipt_entry_only: registration.receipt_entry_only,
        binding: binding.to_vec(),
        marker,
        integrity: registration.integrity.map(|digest| Blob { digest }),
        external_plan: registration.external_plan,
        external_index: registration.external_index,
        cache: cache.as_ref().map(|cache| metadata::installs::disk_identity(cache).map_err(evidence_error(CACHE_DIRECTORY))).transpose()?,
    };
    Ok((record, cache))
}

// 读取器会消费部分或整份原件；交给恢复库之前总是回到文件头。
fn check_original(file: &mut File, (leaf, digest): (&str, &str), (row, known_plan): (&Installed, Option<&Plan>)) -> io::Result<()> {
    if leaf == PLAN {
        return check_plan(file, digest, (row, known_plan));
    }
    verification::check_evidence(file, row).map_err(|_| invalid("原安装校验清单格式或任务身份不符"))?;
    file.rewind()
}

fn check_plan(file: &mut File, digest: &str, (row, known): (&Installed, Option<&Plan>)) -> io::Result<()> {
    // 正在发布时复用已经由写者解析的计划；两条路径都已按登记摘要校验字节。
    if let Some(plan) = known {
        return plan_matches(plan, row);
    }
    let plan = Plan::read_verified(&*file, digest).map_err(|_| invalid("冻结计划格式或摘要不符"))?;
    plan_matches(&plan, row)?;
    file.rewind()
}

pub(crate) fn capture(data: &Path, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    // 领取顺序不授权恢复；每个失败留下自己的报告，其他游戏仍可采集。
    let mut stmt = db.prepare("SELECT game_id,job_id FROM game_installations ORDER BY game_id").map_err(io::Error::other)?;
    let games = stmt.query_map([], |r| r.try_into()).map_err(io::Error::other)?;
    let source = Source { data, db };
    for id in games {
        let (game, job): (String, i64) = id.map_err(io::Error::other)?;
        source.capture((game, job), snapshot);
    }
    Ok(())
}

pub(crate) fn capture_archive((data, db): (&Path, &Connection), (game, job): (&str, i64), snapshot: &mut Snapshot) -> io::Result<()> {
    let found = Source { data, db }.installed(game, job)?.ok_or_else(|| invalid("游戏有未结卸载，不能归档"))?;
    restore::guard_tasks(db, &found.row)?;
    found.stash(snapshot, key(game, job), true);
    Ok(())
}

impl Source<'_> {
    fn capture(&self, (game, job): (String, i64), snapshot: &mut Snapshot) {
        let key = key(&game, job);
        let result = self.installed(&game, job);
        match result {
            Ok(Some(found)) => {
                let archive_ready = restore::guard_tasks(self.db, &found.row).is_ok();
                found.stash(snapshot, key, archive_ready);
            }
            Ok(None) => {
                snapshot.deferred.insert((KIND.into(), key.clone()));
                snapshot.issues.push((KIND.into(), key, "游戏存在已核对的未结卸载，请通过原游戏卸载继续".into()));
            }
            Err(error) => self.issue(snapshot, (&game, key), error),
        }
    }

    fn installed(&self, game: &str, job: i64) -> io::Result<Option<Captured>> {
        let row = registry::lookup(self.db, game)?.ok_or_else(|| invalid("游戏登记不一致"))?;
        if row.job_id != job {
            return Err(invalid("游戏登记任务已变化"));
        }
        // 只有经物理身份验证的未结卸载是可延期状态，其他变化继续报告。
        if removal(self.db, job)? && uninstall::pending_recovery(self.data, self.db, &row)? {
            return Ok(None);
        }
        observe(self, row, None).map(Some)
    }

    fn issue(&self, snapshot: &mut Snapshot, (game, key): (&str, String), error: io::Error) {
        // 含凭据的计划连现场见证也不采集，页面只收到需要重新配置的诊断。
        if private_plan(&error) {
            snapshot.issues.push(("credential".into(), key, error.to_string()));
            return;
        }
        if let Ok(raw) = witness::capture(self, game) {
            // 只能读到指纹时也记录现场，供后续确认检查原件是否变化。
            // 连续两轮检查可比较这个指纹，不需要把未信任的对象存进恢复库。
            snapshot.witnesses.insert((KIND.into(), key.clone()), raw);
        }
        // 见证不是恢复载荷；即使能固定现场，证据仍不足以重新登记。
        // 见证不可读取时保留原始失败原因，不把报错降级为删除。
        let reason =
            if is_evidence_error(&error) { error.to_string() } else { format!("游戏证据未核验，未重新登记：{error}") };
        snapshot.issues.push((KIND.into(), key, reason));
    }
}

fn private_plan(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause| cause.is::<PrivatePlan>())
}

// 写者读回的是业务事务提交后的值，而不是复用准备阶段的 JSON。
pub(in crate::server::game_install) fn value(
    (data, db): (&Path, &Connection),
    game: &str,
    plan: Option<&Plan>,
) -> io::Result<Option<Value>> {
    registry::lookup(db, game)?.map(|row| observe(&Source { data, db }, row, plan).map(|r| r.value)).transpose()
}

// 仍在发布事务内，只取该任务的原件；不同任务的同名缓存不作候选。
pub(in crate::server::game_install) fn candidate(data: &Path, db: &Connection, (plan, id): (&Plan, i64)) -> io::Result<Item> {
    let game = &plan.game_id;
    let row = registry::lookup(db, game)?.ok_or_else(|| invalid("游戏登记已变化"))?;
    if row.job_id != id {
        return Err(invalid("游戏登记任务已变化"));
    }
    let after = observe(&Source { data, db }, row, Some(plan))?;
    for (digest, file) in after.files {
        metadata::store_blob_expected(file, &digest)?;
    }
    Ok(Item { kind: KIND.into(), key: key(game, id), value: after.value })
}
