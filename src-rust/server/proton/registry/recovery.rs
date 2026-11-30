//! 只归档经过核验的组件发布树，不把暂存目录或操作意图当成已安装。
//! 还原和发布的事务由组件写者持有；验证过程不创建目录或补写收据。
use super::{Kind, Row, conflict, installation, journal, lookup, projection, registered, transition};
use crate::server::{
    database::Database,
    filesystem::{UserDirs, descriptor, open_existing},
    metadata::{self, Item, Snapshot},
    proton::{adoption, layout, library::Receipt},
    task_cache,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io,
    path::Path,
};

pub(crate) const KIND: &str = "installed-component";
const KINDS: [Kind; 3] = [Kind::Proton, Kind::Dxvk, Kind::Vkd3d];

// 卷上对象身份单独绑定；相同收据内容不能让同名替换获得卸载权。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    format_version: u32,
    component: Kind,
    receipt: Receipt,
    family_dir: String,
    version_dir: String,
    family_id: Option<String>,
    package: String,
    tree: [u64; 4],
    marker: [u64; 4],
}

fn key(kind: Kind, id: &str) -> String {
    format!("{}/{id}", kind.directory())
}

// 恢复键来自受管库类别与收据 ID，不从载荷导入绝对路径。
fn match_key(item: &Item) -> io::Result<Record> {
    let record = Record::deserialize(&item.value)?;
    if record.format_version != 1 || item.key != key(record.component, &record.receipt.id) {
        return Err(conflict());
    }
    Ok(record)
}

fn root(data: &Path, kind: Kind) -> io::Result<File> {
    layout::root_dir(&open_existing(data)?, kind.label())
}

// 意图只能阻止重新登记，不能证明有完成安装。
// 同时占用当前路径但描述另一代次的意图是冲突，不视作可延期操作。
fn pending(data: &Path, kind: Kind, row: &Row) -> io::Result<bool> {
    let data = open_existing(data)?;
    // 新装后可能尚无任务缓存；只有不存在可以当作没有意图，权限错误不能吞掉。
    let cache = match task_cache::local_child(&data, "cache".as_ref()) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let Some(other) = journal::read_intent(&cache, kind)?.filter(|other| row.overlaps(other)) else {
        return Ok(false);
    };
    if !row.same_installation(&other) {
        return Err(conflict());
    }
    Ok(true)
}

impl Record {
    fn row(&self) -> Row {
        let r = &self.receipt;
        super::reserve::recovered_row(r, self.family_id.clone(), (&self.family_dir, &self.version_dir, &self.package))
    }
}

// 沿受管库的两级目录打开真实对象；收据需同时吻合程序登记和发布树。
fn observed(data: &Path, kind: Kind, row: &Row) -> io::Result<Record> {
    if !row.valid() {
        return Err(conflict());
    }
    let library = root(data, kind)?;
    let family = layout::local_dir(&library, &row.family_dir)?;
    let tree = layout::local_dir(&family, &row.version_dir)?;
    let (receipt, marker) = adoption::registered_evidence(kind, &tree, row)?;
    Ok(Record {
        format_version: 1,
        component: kind,
        receipt,
        family_dir: row.family_dir.clone(),
        version_dir: row.version_dir.clone(),
        family_id: row.family_id.clone(),
        package: row.package_type.clone(),
        tree: metadata::installs::disk_identity(&tree)?,
        marker: metadata::installs::disk_identity(&marker)?,
    })
}

fn published_counts(data: &Path, kind: Kind) -> io::Result<HashMap<String, usize>> {
    // 只检查两级发布目录，不递归读取组件正文。
    let library = root(data, kind)?;
    let mut counts = HashMap::new();
    for family in fs::read_dir(descriptor(&library))? {
        let Some(family) = adoption::visible(family?)? else { continue };
        count_family(kind, &layout::local_dir(&library, &family)?, &mut counts)?;
    }
    Ok(counts)
}

fn count_family(kind: Kind, family: &File, counts: &mut HashMap<String, usize>) -> io::Result<()> {
    for version in fs::read_dir(descriptor(family))? {
        let Some(version) = adoption::visible(version?)? else { continue };
        let tree = layout::local_dir(family, &version)?;
        // 按收据 ID 而非目录名计数，防止两棵树争用同一条登记。
        if let Some(id) = receipt_id(kind, &tree)? {
            *counts.entry(id).or_default() += 1;
        }
    }
    Ok(())
}

fn receipt_id(kind: Kind, tree: &File) -> io::Result<Option<String>> {
    match super::super::library::read_receipt(kind, tree) {
        Ok(receipt) => Ok(Some(receipt.id)),
        // 缺失或格式错误不是收据；权限和 I/O 错误可能隐藏一份重复的有效收据。
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => Ok(None),
        Err(error) => Err(error),
    }
}

fn require_unique(counts: &HashMap<String, usize>, id: &str) -> io::Result<()> {
    if counts.get(id) != Some(&1) {
        return Err(io::Error::other("组件收据缺失或重复，未重新登记"));
    }
    Ok(())
}

// 即使数据库遭替换，可信记录也必须能在原卷重新读出唯一收据。
fn validate(data: &Path, item: &Item) -> io::Result<(Kind, Row)> {
    let record = match_key(item)?;
    let row = record.row();
    if pending(data, record.component, &row)? {
        return Err(io::Error::other("组件存在未结的发布或卸载，未重新登记"));
    }
    let actual = observed(data, record.component, &row).map_err(|_| io::Error::other("组件发布树或原收据不可核验，未重新登记"))?;
    // 校验原件的身份，而非仅比较其可复制的 JSON 文本。
    if actual.tree != record.tree || actual.marker != record.marker || actual.receipt != record.receipt {
        return Err(io::Error::other("组件发布树或原收据已被替换，未重新登记"));
    }
    require_unique(&published_counts(data, record.component)?, &record.receipt.id)?;
    Ok((record.component, row))
}

// 预检不保存现场证据；实际写入时还要重新核对卷上对象。
pub(crate) fn preflight(data: &Path, item: &Item) -> io::Result<()> {
    validate(data, item).map(|_| ())
}

pub(crate) fn restore(data: &Path, db: &Connection, item: &Item) -> io::Result<()> {
    let (kind, row) = validate(data, item)?;
    check_task_id(db, kind, &row)?;
    // 仅修改已有同一次安装的展示字段，不能把新收据嫁接到别的任务。
    const UPDATE: &str = "UPDATE managed_installations SET family_id=?1,family_name=?2,version=?3,arch=?4,
            family_dir=?5,version_dir=?6,package_type=?7,receipt_defaults=?8
         WHERE kind=?9 AND release_id=?10 AND install_job IS ?11";
    let updated = db.execute(
        UPDATE,
        params![
            row.family_id,
            row.family_name,
            row.version,
            row.arch,
            row.family_dir,
            row.version_dir,
            row.package_type,
            row.receipt_defaults,
            kind.directory(),
            row.id,
            row.install_job
        ],
    );
    match updated.map_err(io::Error::other)? {
        1 => Ok(()),
        // 没有匹配行时让正式登记流程判断冲突，不能直接覆盖旧任务。
        _ => transition::install(db, kind, &row).map_err(io::Error::other),
    }
}

fn check_task_id(db: &Connection, kind: Kind, row: &Row) -> io::Result<()> {
    let Some(id) = row.install_job else {
        return Ok(());
    };
    // 历史号不能因业务库部分重建而授给另一次下载。
    let taken = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM install_history WHERE job_id=?1 AND NOT (kind=?2 AND release_id=?3 AND phase='complete'))",
            params![id, kind.directory(), row.id],
            crate::server::database::first_column::<bool>,
        )
        .map_err(io::Error::other)?;
    if taken {
        return Err(conflict());
    }
    Ok(())
}

pub(crate) fn capture(data: &Path, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    let sql = projection!("SELECT ", " FROM managed_installations WHERE kind=?1 ORDER BY release_id");
    let mut stmt = db.prepare(sql).map_err(io::Error::other)?;
    for kind in KINDS {
        Library { data, kind, counts: None }.capture(&mut stmt, snapshot)?;
    }
    Ok(())
}

// 每种组件只计算一次发布收据计数；空库或仅有未决卸载时不用走发布树。
struct Library<'a> {
    data: &'a Path,
    kind: Kind,
    counts: Option<io::Result<HashMap<String, usize>>>,
}

impl Library<'_> {
    fn capture(&mut self, stmt: &mut rusqlite::Statement<'_>, snapshot: &mut Snapshot) -> io::Result<()> {
        let mut rows = stmt.query([self.kind.directory()]).map_err(io::Error::other)?;
        while let Some(raw) = rows.next().map_err(io::Error::other)? {
            let id: String = raw.get(0).map_err(io::Error::other)?;
            let key = key(self.kind, &id);
            self.capture_row(raw, key, snapshot);
        }
        Ok(())
    }

    fn capture_row(&mut self, raw: &rusqlite::Row<'_>, key: String, snapshot: &mut Snapshot) {
        let row = match installation(raw) {
            Ok(row) => row,
            Err(error) => return issue(snapshot, key, &io::Error::other(error)),
        };
        match self.value(&row) {
            Ok(Some(value)) => snapshot.items.push(Item { kind: KIND.into(), key, value }),
            // 活跃发布交还原任务重试；不能直接登记为成功安装。
            Ok(None) => {
                snapshot.deferred.insert((KIND.into(), key.clone()));
                snapshot.issues.push((KIND.into(), key, "组件存在未结的发布或卸载，请通过原组件操作继续".into()));
            }
            Err(error) => {
                witness(snapshot, &key, &row);
                issue(snapshot, key, &error);
            }
        }
    }

    fn value(&mut self, row: &Row) -> io::Result<Option<Value>> {
        if pending(self.data, self.kind, row)? {
            return Ok(None);
        }
        let record = observed(self.data, self.kind, row)?;
        // 包括枚举错误也只采一次，不能因第二次碰巧可读而在同份报告中给出相反结论。
        let counts = self.counts.get_or_insert_with(|| published_counts(self.data, self.kind));
        require_unique(counts.as_ref().map_err(|e| io::Error::new(e.kind(), "不能核对组件收据的唯一性"))?, &row.id)?;
        Ok(Some(serde_json::to_value(record)?))
    }
}

fn issue(snapshot: &mut Snapshot, key: String, error: &io::Error) {
    snapshot.issues.push((KIND.into(), key, format!("组件证据未核验，未重新登记：{error}")));
}

// 损坏登记不能提供文件路径，但可用已解码的数据库字段检测报告过期。
// 无法计算见证时不附带指纹；还原仍要独立核验可信收据，不能凭这行恢复。
fn witness(snapshot: &mut Snapshot, key: &str, row: &Row) {
    if let Ok(bytes) = serde_json::to_vec(row) {
        snapshot.witnesses.insert((KIND.into(), key.into()), crate::checksum::hex(Sha256::digest(bytes)));
    }
}

// 发布写者先持组件锁并写准备记录；回读必须发生在源事务提交后。
// 已登记的幂等重放不是用户新保存，不得推进可信代次。
pub(super) fn candidate(db: &Connection, kind: Kind, row: &Row) -> io::Result<Option<Item>> {
    if !metadata::initialized()? || registered(db, kind, row).map_err(io::Error::other)? {
        return Ok(None);
    }
    let data = UserDirs::current()?.data_dir();
    let value = serde_json::to_value(observed(&data, kind, row)?)?;
    Ok(Some(Item { kind: KIND.into(), key: key(kind, &row.id), value }))
}

pub(super) fn prepare_install(db: &Connection, kind: Kind, row: &Row) -> io::Result<Option<String>> {
    let Some(item) = candidate(db, kind, row)? else {
        return Ok(None);
    };
    let change = metadata::prepare_change((&item.kind, &item.key), None, Some(&item.value))?;
    Ok(change)
}

// 从已登记的发布树取实际值，不把请求载荷当作写后证据。
pub(in crate::server::proton) fn publication_value(db: &Connection, item: &Item) -> io::Result<Option<Value>> {
    let record = match_key(item)?;
    current(db, record.component, &record.receipt.id).map(Some)
}

fn current(db: &Connection, kind: Kind, id: &str) -> io::Result<Value> {
    let data = UserDirs::current()?.data_dir();
    let row = lookup(db, kind, id).map_err(io::Error::other)?.ok_or_else(conflict)?;
    Ok(serde_json::to_value(observed(&data, kind, &row)?)?)
}

pub(super) fn finish_install(db: &Database, change: Option<String>, (kind, id): (Kind, &str)) -> io::Result<()> {
    let Some(change) = change else { return Ok(()) };
    // 只在源事务提交后打开读连接；确认失败时保留未决凭据，不掩盖已发生的安装。
    let conn = db.read_connection().map_err(io::Error::other).map_err(metadata::unprotected)?;
    let actual = current(conn, kind, id).map_err(metadata::unprotected)?;
    metadata::finish(Some(change), Some(&actual))
}

// 先留下删除凭据再执行卸载；挂起意图不等同于已删除。
pub(super) fn prepare_removal(kind: Kind, row: &Row) -> io::Result<()> {
    if metadata::initialized()? {
        let data = UserDirs::current()?.data_dir();
        let before = serde_json::to_value(observed(&data, kind, row)?)?;
        // 删除提交后由 deletion 按发布键取回凭据，不在此阶段完成。
        return metadata::prepare_change((KIND, &key(kind, &row.id)), Some(&before), None).map(drop);
    }
    Ok(())
}

pub(super) fn deletion(kind: Kind, id: &str) -> io::Result<Option<String>> {
    metadata::prepared_deletion(KIND, &key(kind, id))
}
