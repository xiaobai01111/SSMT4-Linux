//! 总索引确定应存在的子清单，账本再对每个已发布文件的版本作交叉验证。

use super::{Changes, Disk, Item, PACKAGE, credentials, format, invalid};
use crate::server::resource_updater::{
    ledger::Ledger,
    manifest::{self, INDEX, Index},
    origins::Origins,
};
use crate::server::resource_version::ResourceVersion;
use serde_json::{Map, Value, json};
use std::{borrow::Cow, fs::File, io};

// 索引中列出的每个受管路径都要有账本条目，目录名本身不提供发布证据。
fn files_covered<'a>(paths: impl IntoIterator<Item = &'a str>, ledger: &Ledger) -> io::Result<()> {
    for path in paths {
        if ledger.version(path)?.is_none() {
            return Err(invalid());
        }
    }
    Ok(())
}

// 老索引没有 files 时，仍须覆盖可从活动树识别出的清单。
fn check_coverage(index: &Index, ledger: &Ledger, inferred: &[String]) -> io::Result<()> {
    let paths = index.files.as_deref().unwrap_or(inferred);
    files_covered(paths.iter().map(String::as_str), ledger)
}

// 只有索引、子清单和账本全部缺失才是尚未初始化，不是损坏。
fn observed_ledger<'a>(root: &File, proposed: Option<&'a Ledger>, empty: bool) -> io::Result<Option<Cow<'a, Ledger>>> {
    if let Some(ledger) = proposed {
        return Ok(Some(Cow::Borrowed(ledger)));
    }
    match Disk::read_at(root, PACKAGE)? {
        Some(bytes) => Ledger::from_bytes(&bytes).map(Cow::Owned).map(Some).map_err(|_| invalid()),
        None if empty => Ok(None),
        None => Err(invalid()),
    }
}

// 账本版本只表示预期发布内容，仍须用现有的完整清单校验确认。
fn check_version(path: &str, raw: &[u8], expected: ResourceVersion) -> io::Result<()> {
    let found = manifest::validate_local(path, raw)?;
    if found != expected {
        return Err(invalid());
    }
    Ok(())
}

// 保存字段前排除认证信息，排除列表记录的是字段角色而不是实际值。
fn observe_manifest(path: &str, raw: &[u8], excluded: &mut Vec<String>) -> io::Result<Value> {
    let mut fields = format::toml_value(raw)?;
    credentials::redact(&mut fields, path, excluded);
    Ok(fields)
}

// 候选发布只替换本次写入的清单，仍须核对其余清单的活动字节。
fn read_manifest<'a>(root: &File, path: &str, replaced: Option<(&str, &'a [u8], &Ledger)>) -> io::Result<Option<Cow<'a, [u8]>>> {
    if let Some((target, bytes, _)) = replaced
        && path == target
    {
        return Ok(Some(Cow::Borrowed(bytes)));
    }
    Ok(Disk::read_at(root, path)?.map(Cow::Owned))
}

// 增量业务发布在持锁时用候选清单和候选账本采集后态，不修改任何活动文件。
pub(in crate::server) fn tree_value(root: &File, replaced: Option<(&str, &[u8], &Ledger)>) -> io::Result<Option<Value>> {
    let read = |path: &str| read_manifest(root, path, replaced);
    let index = read(INDEX)?;
    let entries = Disk::manifests_at(root)?;
    let Some(ledger) = observed_ledger(root, replaced.map(|(_, _, ledger)| ledger), index.is_none() && entries.is_empty())? else {
        return Ok(None);
    };
    let index = index.ok_or_else(invalid)?;
    verify_index(&index, &ledger, &entries)?;
    read_tree(&index, &ledger, read).map(Some)
}

fn verify_index(index: &[u8], ledger: &Ledger, entries: &[String]) -> io::Result<()> {
    let parsed = Index::from_bytes(index).map_err(|_| invalid())?;
    Origins::snapshot(index).map_err(|_| invalid())?;
    check_coverage(&parsed, ledger, entries)?;
    if ledger.version(INDEX)? != Some(parsed.version) {
        return Err(invalid());
    }
    Ok(())
}

fn read_tree<'a>(index: &[u8], ledger: &Ledger, read: impl Fn(&str) -> io::Result<Option<Cow<'a, [u8]>>>) -> io::Result<Value> {
    let mut manifests = Map::new();
    let mut excluded = Vec::new();
    for (path, expected) in ledger.entries().filter(|(path, _)| path != INDEX) {
        let raw = read(&path)?.ok_or_else(invalid)?;
        check_version(&path, &raw, expected)?;
        let fields = observe_manifest(&path, &raw, &mut excluded)?;
        manifests.insert(path, fields);
    }
    manifests.insert(INDEX.into(), observe_manifest(INDEX, index, &mut excluded)?);
    // 依账本的稳定路径顺序记录清单和排除角色，确保手动扫描与业务写入一致。
    Ok(json!({"formatVersion":1,"ledger":ledger,"manifests":manifests,"needsConfiguration":excluded}))
}

// 从账本迭代白名单；多余的恢复字段即使能渲染为 TOML 也不能写入。
fn manifest_files(root: Option<&File>, ledger: &Ledger, mut desired: Map<String, Value>) -> io::Result<Changes> {
    let mut files = Changes::new();
    for (path, expected) in ledger.entries() {
        let value = desired.remove(&path).ok_or_else(invalid)?;
        let raw = format::render(&path, value, root)?;
        check_version(&path, &raw, expected)?;
        files.insert(path, Some(raw));
    }
    if !desired.is_empty() {
        return Err(invalid());
    }
    Ok(files)
}

// 版本和路径必须从原账本得到佐证；新账本没有权限删除用户自行放置的同名文件。
pub(super) fn can_remove(ledger: &Ledger, path: &str, raw: &[u8]) -> io::Result<bool> {
    let Some(version) = ledger.version(path)? else { return Ok(false) };
    match manifest::validate_local(path, raw) {
        Ok(found) if found == version => (),
        Ok(_) | Err(_) => return Ok(false),
    }
    if credentials::contains_secret(&format::toml_value(raw)?) {
        return Err(credentials::unavailable());
    }
    Ok(true)
}

fn current_ledger(root: &File) -> io::Result<Option<Ledger>> {
    let Some(raw) = Disk::read_at(root, PACKAGE)? else { return Ok(None) };
    // 损坏的账本不能证明待删除文件的归属，但可以作为待保全的损坏原件。
    match Ledger::from_bytes(&raw) {
        Ok(ledger) => Ok(Some(ledger)),
        Err(_) => Ok(None),
    }
}

// 未获准删除的清单仍参与旧索引的隐式覆盖检查，不会误当成本批次已移除。
fn removal_candidates(root: Option<&File>, desired: &Ledger, files: &mut Changes) -> io::Result<Vec<String>> {
    let Some(root) = root else { return Ok(Vec::new()) };
    let original = current_ledger(root)?;
    let mut inferred = Vec::new();
    for path in Disk::manifests_at(root)? {
        if desired.version(&path)?.is_some() {
            continue;
        }
        let raw = Disk::read_at(root, &path)?.ok_or_else(invalid)?;
        let removable = original.as_ref().map(|ledger| can_remove(ledger, &path, &raw)).transpose()?;
        if removable == Some(true) {
            files.insert(path, None);
            continue;
        }
        inferred.push(path);
    }
    Ok(inferred)
}

// 账本重新按活动格式解析，不因恢复载荷能反序列化就认定它可发布。
pub(super) fn restore_files(root: Option<&File>, item: &Item) -> io::Result<Changes> {
    let ledger: Ledger = serde_json::from_value(item.value["ledger"].clone()).map_err(|_| invalid())?;
    let raw_ledger = ledger.to_bytes().map_err(|_| invalid())?;
    Ledger::from_bytes(&raw_ledger).map_err(|_| invalid())?;
    let desired = item.value["manifests"].as_object().ok_or_else(invalid)?.clone();
    let mut files = manifest_files(root, &ledger, desired)?;
    let index = files.get(INDEX).and_then(Option::as_deref).ok_or_else(invalid)?;
    let parsed = Index::from_bytes(index).map_err(|_| invalid())?;
    Origins::snapshot(index).map_err(|_| credentials::unavailable())?;
    // 候选索引有效后才确定旧清单的去留；所有变化最后交给同一发布批次。
    let inferred = removal_candidates(root, &ledger, &mut files)?;
    check_coverage(&parsed, &ledger, &inferred)?;
    files.insert(PACKAGE.into(), Some(raw_ledger));
    Ok(files)
}
