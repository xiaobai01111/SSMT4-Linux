//! 应用端只从可信载荷取摘要；原路径由当前布局和已核验的目录描述符导出。
//! 外置原件的发布可独立恢复，业务登记则只能由调用者在同一事务内写入。
//! 缺少卷、目录身份或摘要的任何一项都保留现场，不试探性写入再回滚。
use super::{
    Blob, CACHE_DIRECTORY, Record, RecoverySite, cache_parent, check_original, completion, deploy, evidence, evidence_error, invalid,
    manifest, metadata, storage, verify_bytes,
};
use crate::server::{
    database::first_column,
    download::object_identity,
    filesystem::{descriptor, ensure_writable_mount},
    game_install::registry::Installed,
    metadata::Item,
};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

impl Record {
    fn from_item(item: &Item) -> io::Result<Self> {
        Self::from_value(&item.key, &item.value)
    }

    fn from_value(key: &str, value: &Value) -> io::Result<Self> {
        let record = Self::deserialize(value)?;
        if !record.matches_key(key) || !record.valid_format() || !record.valid_digests() {
            return Err(invalid("游戏恢复凭据格式或任务身份无效"));
        }
        // 收据只接受原本体相对路径，或受管 Prefix 的 C: 可执行入口。
        record.receipt.validate_entry()?;
        record.launcher.as_deref().map(manifest::validate_path).transpose()?;
        Ok(record)
    }

    fn matches_key(&self, key: &str) -> bool {
        let row = &self.receipt;
        row.job_id > 0 && manifest::valid_id(&row.game_id) && key == super::key(&row.game_id, row.job_id)
    }

    fn valid_format(&self) -> bool {
        // 外置原件和父目录身份同生同灭；不能用当前的目录为旧内容补造绑定。
        self.format_version == 1
            && self.binding.len() == 64
            && (!self.external_index || self.integrity.is_some())
            && (self.external_plan || self.external_index) == self.cache.is_some()
    }

    fn valid_digests(&self) -> bool {
        self.plan.digest == self.receipt.plan_sha256
            // 外置索引也只凭登记摘要恢复，不能从当前正在编辑的文件推导摘要。
            && manifest::hex(&self.plan.digest, 64)
            && self.integrity.as_ref().is_none_or(|blob| manifest::hex(&blob.digest, 64))
    }

    fn check_disk(&self, data: &Path) -> io::Result<Option<File>> {
        let site = RecoverySite::open(data, &self.receipt)?;
        let expected = self.binding.as_slice().try_into().map_err(|_| invalid("游戏本体绑定格式不符"))?;
        let device = site.verify(data, (expected, self.marker))?;
        self.cache.map(|expected| verified_parent(site.root(), expected, device)).transpose()
    }

    // 预检、断点探测和实际应用采用同一套格式与身份约束。
    fn preflight(&self, data: &Path, write: bool) -> io::Result<Option<File>> {
        let cache = self.check_disk(data)?;
        let mut destination = None;
        // 恢复库重新验证对象摘要；随后仍须按当前安装语义解析内容。
        for (blob, external, leaf) in self.blobs() {
            let mut file = metadata::open_blob(&blob.digest)?;
            check_original(&mut file, (leaf, &blob.digest), (&self.receipt, None))?;
            destination = missing_destination(cache.as_ref(), (external, leaf, &blob.digest), &file)?.or(destination);
        }
        if write && let Some(destination) = destination {
            ensure_writable_mount(destination)?;
        }
        Ok(cache)
    }
}

fn verified_parent(root: &File, expected: [u64; 4], device: u64) -> io::Result<File> {
    let dir = cache_parent(root)?;
    let identity = metadata::installs::disk_identity(&dir).map_err(evidence_error(CACHE_DIRECTORY))?;
    if expected[0] != device || identity[1..] != expected[1..] {
        return Err(evidence(CACHE_DIRECTORY));
    }
    Ok(dir)
}

// 调用方已比对逻辑字段；两份物理投影均须与同一组已固定的原件吻合。
pub(crate) fn same_site_after_renumbering(data: &Path, key: &str, (actual, trusted): (&Value, &Value)) -> io::Result<bool> {
    let actual = Record::from_value(key, actual)?;
    let trusted = Record::from_value(key, trusted)?;
    if actual.marker[0] == trusted.marker[0] {
        return Ok(false);
    }
    let site = RecoverySite::open(data, &trusted.receipt)?;
    if site.binding()?.as_slice() != actual.binding || site.marker()? != actual.marker {
        return Ok(false);
    }
    let expected = trusted.binding.as_slice().try_into().map_err(|_| invalid("游戏本体绑定格式不符"))?;
    let device = site.verify(data, (expected, trusted.marker))?;
    match (actual.cache, trusted.cache) {
        (None, None) => Ok(true),
        (Some(actual), Some(trusted)) => Ok(metadata::installs::disk_identity(&verified_parent(site.root(), trusted, device)?)? == actual),
        _ => Ok(false),
    }
}

fn external(cache: &File, leaf: &str, digest: &str) -> io::Result<bool> {
    match deploy::regular(cache, Path::new(leaf)) {
        Ok(mut file) => verify_bytes(&mut file, digest).map(|()| true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn missing_destination<'a>(
    cache: Option<&'a File>,
    (is_external, leaf, digest): (bool, &str, &str),
    file: &File,
) -> io::Result<Option<&'a File>> {
    // 只补丢失的原件；同名文件已经存在但摘要不符就停止。
    if is_external {
        let cache = cache.ok_or_else(|| invalid("缺少原校验父目录"))?;
        return external(cache, leaf, digest).map(|present| (!present).then_some(cache));
    }
    if storage::length(file)? > storage::INLINE {
        return Err(invalid("恢复原件大于当前内联上限"));
    }
    Ok(None)
}

pub(crate) fn preflight(data: &Path, item: &Item) -> io::Result<()> {
    Record::from_item(item)?.preflight(data, false).map(drop)
}

pub(crate) fn preflight_write(data: &Path, item: &Item) -> io::Result<()> {
    Record::from_item(item)?.preflight(data, true).map(drop)
}

pub(crate) fn resumable(data: &Path, item: &Item) -> io::Result<bool> {
    // 至少一份原外置文件已出现才视为可能中断；其它原件已在预检中核对。
    let record = Record::from_item(item)?;
    let Some(cache) = record.preflight(data, false)? else {
        return Ok(false);
    };
    for (blob, is_external, leaf) in record.blobs() {
        // 内联对象始终无发布阶段，不能把它们算作断点续作的磁盘证据。
        if is_external && external(&cache, leaf, &blob.digest)? {
            return Ok(true);
        }
    }
    Ok(false)
}

// 拿到原目录描述符后才写私有暂存文件；每次发布前回查身份，且绝不覆盖。
pub(crate) fn publish(data: &Path, item: &Item) -> io::Result<()> {
    let record = Record::from_item(item)?;
    let Some(cache) = record.preflight(data, false)? else { return Ok(()) };
    for (blob, is_external, leaf) in record.blobs() {
        if is_external {
            publish_original(&record, (data, &cache), (leaf, &blob.digest))?;
        }
    }
    Ok(())
}

fn publish_original(record: &Record, (data, cache): (&Path, &File), (leaf, digest): (&str, &str)) -> io::Result<()> {
    if external(cache, leaf, digest)? {
        // 同一摘要已落盘是已完成的外置发布，不重复复制。
        return Ok(());
    }
    let source = metadata::open_blob(digest)?;
    let mut temp = tempfile::NamedTempFile::new_in(descriptor(cache))?;
    storage::checked_copy((&source, digest), storage::length(&source)?, temp.as_file_mut())?;
    temp.as_file().sync_all()?;
    // 即使原目录还可经描述符访问，路径已解绑也必须拒绝发布。
    record.check_disk(data)?;
    // 同名文件若在预检后出现，不覆盖它，也不认领这次发布。
    temp.persist_noclobber(descriptor(cache).join(leaf)).map_err(|error| error.error)?;
    cache.sync_all()
}

fn inline(blob: &Blob, external: bool) -> io::Result<Option<Vec<u8>>> {
    if external {
        return Ok(None);
    }
    // 外置内容只恢复路径登记；内联内容才送往 SQLite。
    let file = metadata::open_blob(&blob.digest)?;
    let mut bytes = Vec::with_capacity(storage::length(&file)? as usize);
    // 读入上限多一个字节，能区分恰好到边界与源在读取中增大。
    file.take(storage::INLINE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > storage::INLINE {
        return Err(invalid("内联安装原件超出限额"));
    }
    Ok(Some(bytes))
}

// 只恢复已核验登记；不写历史、任务阶段、缓存清理权或卸载意图。
pub(crate) fn restore(data: &Path, db: &Connection, item: &Item) -> io::Result<()> {
    let record = Record::from_item(item)?;
    let cache = record.preflight(data, false)?;
    guard_tasks(db, &record.receipt)?;
    save_registration(db, &record)?;
    save_originals(db, &record, cache.as_ref())?;
    // 已有成功历史不用重放；缺历史仅补已核实的最小完成关联。
    if !completion(db, &record.receipt)? {
        let proof = "INSERT INTO game_installation_proofs(job_id) VALUES (?1)";
        let inserted = db.execute(proof, [record.receipt.job_id]).map_err(io::Error::other)?;
        if inserted != 1 {
            return Err(invalid("恢复发布证明未提交"));
        }
    }
    Ok(())
}

pub(super) fn guard_tasks(db: &Connection, row: &Installed) -> io::Result<()> {
    // 同一个业务 ID 或任务编号有未结工作时，都不能插入另一个归属关系。
    let active: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM download_tasks WHERE kind='game' AND (job_id=?1 OR json_extract(record,'$.game_id')=?2)
            AND json_extract(record,'$.phase') NOT IN ('complete','cancelled','failed'))
        OR EXISTS(SELECT 1 FROM download_tasks WHERE job_id=?1 AND kind<>'game')
        OR EXISTS(SELECT 1 FROM install_history WHERE job_id=?1 AND NOT(kind='game' AND phase='complete' AND release_id=?2))
        OR EXISTS(SELECT 1 FROM game_removals r JOIN game_installations i USING(job_id) WHERE r.job_id=?1 OR i.game_id=?2)",
            params![row.job_id, row.game_id],
            first_column,
        )
        .map_err(io::Error::other)?;
    if active {
        return Err(invalid("游戏存在未结操作或任务号冲突，未重新登记"));
    }
    Ok(())
}

fn save_registration(db: &Connection, record: &Record) -> io::Result<()> {
    let row = &record.receipt;
    let integrity = record.integrity.as_ref().map(|r| r.digest.as_str());
    // 复写仅限原代次；保留约束在 UPSERT 内，不能用前置读替代。
    let sql = "INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256,integrity_sha256,body_id,required_launcher,prefix_launcher)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
        ON CONFLICT (game_id) DO UPDATE SET folder=excluded.folder,channel=excluded.channel,quality=excluded.quality,
            version=excluded.version,entry=excluded.entry,plan_sha256=excluded.plan_sha256,
            integrity_sha256=excluded.integrity_sha256,required_launcher=excluded.required_launcher,
            prefix_launcher=COALESCE(excluded.prefix_launcher,game_installations.prefix_launcher),
            body_id=excluded.body_id,migrated_body_id=NULL
        WHERE job_id=excluded.job_id";
    // 未登记的行可插入；存在同名但不同安装任务时保持现状。
    let values = params![
        row.game_id,
        row.job_id,
        row.folder,
        row.channel,
        row.quality,
        row.version,
        row.entry,
        row.plan_sha256,
        integrity,
        record.binding,
        record.launcher,
        record.receipt_entry_only.then_some("null")
    ];
    let changed = db.execute(sql, values).map_err(io::Error::other)?;
    if changed != 1 {
        return Err(invalid("已有其他安装代次，未重新登记"));
    }
    Ok(())
}

fn save_originals(db: &Connection, record: &Record, cache: Option<&File>) -> io::Result<()> {
    let row = &record.receipt;
    let integrity = record.integrity.as_ref().map(|r| r.digest.as_str());
    // 即使前置步骤已读过对象，写入 SQLite 的字节也从按摘要寻址的原件重读。
    let plan_bytes = inline(&record.plan, record.external_plan)?;
    let index_bytes = record.integrity.as_ref().map(|b| inline(b, record.external_index)).transpose()?.flatten();
    let cache_id = cache.map(object_identity).transpose()?;
    // 数据库内仅使用固定叶名，且绝不接管正在暂存的原件。
    let changed = db.execute(
        "INSERT INTO game_installed_metadata(job_id,plan_sha256,plan_bytes,plan_path,integrity_sha256,integrity_bytes,integrity_path,cache_id)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(job_id) DO UPDATE SET plan_sha256=excluded.plan_sha256, integrity_sha256=excluded.integrity_sha256,
            plan_bytes=excluded.plan_bytes, plan_path=excluded.plan_path, integrity_bytes=excluded.integrity_bytes,
            integrity_path=excluded.integrity_path, cache_id=excluded.cache_id
         WHERE stage_name IS NULL",
        params![row.job_id, row.plan_sha256, plan_bytes, record.external_plan.then_some("cache/plan.json"), integrity, index_bytes,
            record.external_index.then_some("cache/integrity.jsonl"), cache_id],
    // 停止于受保护的暂存记录，不能把条件写入零行解释为幂等成功。
    ).map_err(io::Error::other)?;
    if changed != 1 {
        return Err(invalid("原件登记存在未结操作或由其他任务证明，未重新登记"));
    }
    Ok(())
}
