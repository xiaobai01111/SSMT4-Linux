//! 无法证明游戏包完整时不建立恢复点；同一游戏 ID 的多个目录不能互相覆盖。

use super::proof::{self, FileProof};
use super::{
    CATALOG, CONFIG, CONFIG_LIMIT, DESCRIPTOR, Disk, FILE_LIMIT, File, Game, Item, Package, Snapshot, Value, bytes, configuration, files,
    invalid, io, json, json_object, model, parent, resources, signed, stage,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
};

// 描述符绑定游戏 ID、配置和安装索引；缺少描述符的本机包不冒充已交付候选。
fn descriptor_fields(
    dir: &File,
    (id, config, catalog): (&str, &[u8], &[u8]),
    media: &BTreeMap<String, FileProof>,
) -> io::Result<(Value, Option<String>)> {
    let Some(raw) = bytes(dir, DESCRIPTOR, stage::descriptor_limit())? else { return Ok((Value::Null, None)) };
    let descriptor = Package::from_bytes(&raw).map_err(|_| invalid())?;
    if descriptor.id != id || !signed(&descriptor, CONFIG, config) || !signed(&descriptor, CATALOG, catalog) {
        return Err(invalid());
    }
    proof::verify_media(&descriptor, media)?;
    Ok((serde_json::to_value(descriptor)?, Some(model::digest(&raw))))
}

// 正常发布在持资源锁时也调用此投影，确保回读值与启停扫描的值相同。
pub(in crate::server::resource_updater::game) fn observe(dir: &File, folder: &str) -> io::Result<Option<(String, Value)>> {
    let Some(raw) = bytes(dir, CONFIG, CONFIG_LIMIT)? else { return Ok(None) };
    let mut config = resources::toml_value(&raw)?;
    // Game 下可能存在其他类型的资源，没有声明为游戏的文档不进入快照。
    if config["type"] != "game" {
        return Ok(None);
    }
    let game = Game::from_bytes(folder, &raw).map_err(|_| invalid())?;
    let catalog = files::read_data(dir, CATALOG, FILE_LIMIT)?;
    let mut catalog_fields = json_object(&catalog)?;
    let media = proof::media(dir, &game)?;
    let (descriptor, descriptor_hash) = descriptor_fields(dir, (&game.id, &raw, &catalog), &media)?;
    let mut excluded = Vec::new();
    // 可以重建交付原字节时保留原编码，但必须先排除字段和值里的凭据。
    resources::redact(&mut config, CONFIG, &mut excluded);
    let config_encoding = if descriptor_hash.is_some() && excluded.is_empty() {
        let text = String::from_utf8(raw).map_err(|_| invalid())?;
        Some(text).filter(|raw| proof::safe_config_encoding(raw))
    } else {
        None
    };
    resources::redact(&mut catalog_fields, CATALOG, &mut excluded);
    Ok(Some((
        game.id,
        json!({"formatVersion":1,"folder":folder,"config":config,
        "catalog":catalog_fields,"descriptor":descriptor,"descriptorSha256":descriptor_hash,
        "configEncoding":config_encoding,"media":proof::media_value(media),"needsConfiguration":excluded}),
    )))
}

// 解析失败的现场仍可能凭描述符得到归属，但 ID 本身不能证明内容可信。
fn config_id(dir: &File) -> io::Result<Option<String>> {
    let Some(raw) = bytes(dir, CONFIG, CONFIG_LIMIT)? else { return Ok(None) };
    let Ok(table) = toml::from_slice::<toml::Table>(&raw) else { return Ok(None) };
    if table.get("type").and_then(toml::Value::as_str) != Some("game") {
        return Ok(None);
    }
    let id = table.get("id").and_then(toml::Value::as_str);
    Ok(id.filter(|id| model::game_id(id)).map(str::to_owned))
}

// 归属探测不是恢复来源：只有 observe 内完整校验的数据可以进入可信库。
fn known_id(dir: &File) -> Option<String> {
    if let Ok(Some(id)) = config_id(dir) {
        return Some(id);
    }
    let Ok(Some(raw)) = bytes(dir, DESCRIPTOR, stage::descriptor_limit()) else { return None };
    let Ok(package) = Package::from_bytes(&raw) else { return None };
    Some(package.id)
}

fn file_witness(dir: &File, path: &str) -> io::Result<Option<String>> {
    let Some((parent, name)) = files::optional(parent(dir, path, false))? else { return Ok(None) };
    configuration::file_witness(&parent, name)
}

// 损坏值的见证覆盖目录身份与三份元数据；正文由后续离线预检独立证明。
fn witness(dir: &File) -> io::Result<String> {
    let meta = dir.metadata()?;
    let mut hash = Sha256::new();
    hash.update(meta.dev().to_le_bytes());
    hash.update(meta.ino().to_le_bytes());
    // 三个固定角色的分隔符保留缺项位置，不让两个不同现场共享同一摘要。
    for path in [CONFIG, CATALOG, DESCRIPTOR] {
        if let Some(raw) = file_witness(dir, path)? {
            hash.update(raw);
        }
        hash.update([0]);
    }
    Ok(crate::checksum::hex(hash.finalize()))
}

// 索引存在时配置缺失属于未完成包；此处只查目录项，不读取无归属的索引。
fn catalog_exists(dir: &File) -> io::Result<bool> {
    let Some((parent, name)) = files::optional(parent(dir, CATALOG, false))? else { return Ok(false) };
    match rustix::fs::statat(&parent, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

struct Detected {
    key: String,
    result: io::Result<Value>,
}

// 有效和值不可读的候选都参与 ID 去重，防止错将重复包认作可信。
fn detect(dir: &File, folder: &str) -> io::Result<Option<Detected>> {
    let error = match observe(dir, folder) {
        Ok(Some((key, value))) => return Ok(Some(Detected { key, result: Ok(value) })),
        Ok(None) => io::Error::new(io::ErrorKind::NotFound, "Missing game package configuration"),
        Err(error) => error,
    };
    let id = known_id(dir);
    if error.kind() == io::ErrorKind::NotFound && id.is_none() && !catalog_exists(dir)? {
        return Ok(None);
    }
    let key = id.unwrap_or_else(|| format!("folder:{folder}"));
    Ok(Some(Detected { key, result: Err(error) }))
}

fn record_invalid(snapshot: &mut Snapshot, (kind, key): (&str, String), (dir, error): (&File, io::Error)) {
    // 见证不可读时仍上报异常，不能用缺失的摘要证明删除。
    if let Ok(witness) = witness(dir) {
        snapshot.witnesses.insert((kind.into(), key.clone()), witness);
    }
    // 解析错误可能包含私人配置值，报告类型而不是解析器原文。
    snapshot.issues.push((kind.into(), key, format!("Cannot validate game package ({})", error.kind())));
}

// 暂存已验证投影直到扫描结束，后遇到重复 ID 时不会留下先到候选。
struct Scan<'a> {
    kind: &'a str,
    snapshot: &'a mut Snapshot,
    ids: BTreeSet<String>,
    duplicate_ids: BTreeSet<String>,
    items: BTreeMap<String, Item>,
}

impl Scan<'_> {
    fn insert(&mut self, detected: Detected, dir: &File) {
        let Detected { key, result } = detected;
        if !self.ids.insert(key.clone()) {
            self.duplicate_ids.insert(key.clone());
        }
        match result {
            Ok(value) => {
                self.items.insert(key.clone(), Item { kind: self.kind.into(), key, value });
            }
            Err(error) => record_invalid(self.snapshot, (self.kind, key), (dir, error)),
        }
    }

    fn finish(self) {
        let Self { kind, snapshot, duplicate_ids, items, .. } = self;
        // 重复归属连损坏文件的见证也无效，不能据此确认同名的还原目标。
        if duplicate_ids.is_empty() {
            snapshot.items.extend(items.into_values());
            return;
        }
        snapshot.witnesses.retain(|(role, id), _| role != kind || !duplicate_ids.contains(id));
        snapshot.issues.extend(duplicate_ids.iter().map(|id| (kind.into(), id.clone(), "Game package ID is not unique".into())));
        snapshot.items.extend(items.into_iter().filter(|(id, _)| !duplicate_ids.contains(id)).map(|(_, item)| item));
    }
}

// 没有 Game 根是可比较的状态；不能读取已有根时由调用者报告异常。
pub(in crate::server) fn capture(root: &File, kind: &str, snapshot: &mut Snapshot) -> io::Result<()> {
    let Some(games) = files::optional(Disk::open_directory(root, "Game"))? else { return Ok(()) };
    let mut scan = Scan { kind, snapshot, ids: BTreeSet::new(), duplicate_ids: BTreeSet::new(), items: BTreeMap::new() };
    for folder in files::folders(&games)?.into_iter().filter(|name| model::package_folder_name(name)) {
        let dir = files::directory(&games, &folder)?;
        if let Some(detected) = detect(&dir, &folder)? {
            scan.insert(detected, &dir);
        }
    }
    scan.finish();
    Ok(())
}

// 离线目标再次按当前目录比对归属，不接受扫描以来新增的同 ID 游戏包。
fn check_unique(games: &File, folder: &str, key: &str) -> io::Result<()> {
    for other in files::folders(games)? {
        let dir = files::directory(games, &other)?;
        let Some(id) = known_id(&dir) else { continue };
        if (other == folder) != (id == key) {
            return Err(invalid());
        }
    }
    Ok(())
}

// 同名目录没有所有权；复核包 ID 唯一后，发布者还须证明各关联正文与备份完全相等。
pub(in crate::server) fn target(root: &File, item: &Item) -> io::Result<File> {
    if !model::game_id(&item.key) || item.value["formatVersion"] != 1 || item.value["deleted"] == true {
        return Err(invalid());
    }
    let folder = item.value["folder"].as_str().filter(|p| model::package_folder_name(p)).ok_or_else(invalid)?;
    let games = files::directory(root, "Game")?;
    check_unique(&games, folder, &item.key)?;
    files::directory(&games, folder)
}
