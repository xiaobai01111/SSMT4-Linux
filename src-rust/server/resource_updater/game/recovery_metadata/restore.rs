//! 预检先重建并验证全部候选，再交给同卷发布批次；不补造缺失的交付摘要。

use super::proof::{self, safe_config_encoding, signed_json};
use super::{
    CATALOG, CONFIG, DESCRIPTOR, FILE_LIMIT, File, Game, Item, Package, Value, bytes, invalid, io, json_object, model, resources, signed,
    stage,
};
use std::collections::BTreeMap;

// 有交付单时每个候选都必须复现其摘要；本地包只要求逻辑内容和实物相符。
struct Publication<'a> {
    dir: &'a File,
    descriptor: Option<&'a Package>,
    original_config: Option<&'a str>,
}

// TOML 和 JSON 都要先保留逻辑字段，不能把另一种格式的结构当成原件。
fn decode_fields(path: &str, raw: &[u8]) -> io::Result<Value> {
    if path == CONFIG { resources::toml_value(raw) } else { json_object(raw) }
}

// 损坏的配置只作同卷原件保全；可读的凭据必须保留在原字段和原来源。
fn read_current(dir: &File, path: &str) -> io::Result<Option<(Vec<u8>, Value)>> {
    let Some(raw) = bytes(dir, path, FILE_LIMIT)? else { return Ok(None) };
    match decode_fields(path, &raw) {
        Ok(fields) => Ok(Some((raw, fields))),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(None),
        Err(error) => Err(error),
    }
}

// 用公开投影做比较，不在回执中暴露当前值仍保有的凭据。
fn projection(mut value: Value, path: &str) -> Value {
    resources::redact(&mut value, path, &mut Vec::new());
    value
}

// 归档不是可信来源的明文备份；还原时再次拒绝任何被排除的字段。
fn public_fields(desired: &Value, path: &str) -> io::Result<Value> {
    let fields = projection(desired.clone(), path);
    if &fields != desired {
        return Err(invalid());
    }
    Ok(fields)
}

enum Encoding {
    Keep(Vec<u8>),
    Rebuild(Value),
}

impl Publication<'_> {
    fn bytes(&self, path: &str, desired: &Value) -> io::Result<Vec<u8>> {
        let fields = match self.encoding(path, desired)? {
            Encoding::Keep(raw) => return Ok(raw),
            Encoding::Rebuild(fields) => fields,
        };
        if path == CONFIG {
            return self.config_bytes(fields, desired);
        }
        match self.descriptor {
            Some(descriptor) => signed_json(&fields, |bytes| signed(descriptor, path, bytes)),
            None => Ok(serde_json::to_vec(&fields)?),
        }
    }

    // 已符合公开投影及交付摘要的活动字节无需重编码；其他情况先保留活动秘密。
    fn encoding(&self, path: &str, desired: &Value) -> io::Result<Encoding> {
        let mut fields = public_fields(desired, path)?;
        let Some((raw, current)) = read_current(self.dir, path)? else { return Ok(Encoding::Rebuild(fields)) };
        let may_keep = self.descriptor.is_none_or(|proof| signed(proof, path, &raw));
        if may_keep && projection(current.clone(), path) == *desired {
            return Ok(Encoding::Keep(raw));
        }
        resources::merge_credentials(&mut fields, current)?;
        Ok(Encoding::Rebuild(fields))
    }

    // 重用归档编码既要字段相等，又要通过凭据过滤和原始摘要的证明。
    fn config_bytes(&self, fields: Value, desired: &Value) -> io::Result<Vec<u8>> {
        let Some(descriptor) = self.descriptor else { return resources::toml_bytes(fields, false) };
        let original = self.original_config.filter(|raw| &fields == desired && valid_encoding(raw, desired));
        if let Some(original) = original
            && signed(descriptor, CONFIG, original.as_bytes())
        {
            return Ok(original.as_bytes().to_vec());
        }
        let raw = resources::toml_bytes(fields, false)?;
        if signed(descriptor, CONFIG, &raw) {
            return Ok(raw);
        }
        Err(io::Error::new(io::ErrorKind::InvalidData, "The original signed game source configuration cannot be reconstructed"))
    }
}

fn valid_encoding(raw: &str, desired: &Value) -> bool {
    safe_config_encoding(raw) && resources::toml_value(raw.as_bytes()).is_ok_and(|value| &value == desired)
}

// 没有交付单的本地包不能通过还原移除后来的交付单；两者的证据边界不同。
fn descriptor_bytes(dir: &File, item: &Item) -> io::Result<Option<Vec<u8>>> {
    let current = bytes(dir, DESCRIPTOR, stage::descriptor_limit())?;
    let desired = &item.value["descriptor"];
    let digest = &item.value["descriptorSha256"];
    if desired.is_null() {
        if current.is_some() || !digest.is_null() {
            return Err(invalid());
        }
        return Ok(None);
    }
    let expected = digest.as_str().ok_or_else(invalid)?;
    let matches = |raw: &[u8]| model::digest(raw) == expected;
    if let Some(raw) = current.filter(|raw| matches(raw)) {
        return Ok(Some(raw));
    }
    signed_json(desired, matches).map(Some)
}

// 交付描述符并不单靠身份授权；回读后也须与可信结构逐字段一致。
fn descriptor(raw: Option<&[u8]>, item: &Item) -> io::Result<Option<Package>> {
    let Some(raw) = raw else { return Ok(None) };
    let descriptor = Package::from_bytes(raw).map_err(|_| invalid())?;
    if descriptor.id != item.key || serde_json::to_value(&descriptor)? != item.value["descriptor"] {
        return Err(invalid());
    }
    Ok(Some(descriptor))
}

// 包内正文只读。媒体或其他受签名文件丢失时不能补造新交付单。
fn verify_contents(publication: &Publication<'_>, game: &Game, item: &Item) -> io::Result<()> {
    if game.id != item.key {
        return Err(invalid());
    }
    let media = proof::media(publication.dir, game)?;
    if let Some(descriptor) = publication.descriptor {
        proof::verify_body(publication.dir, descriptor, &media)?;
    }
    if proof::media_value(media) != item.value["media"] {
        return Err(invalid());
    }
    Ok(())
}

// 批次只包含三种元数据；拥有目录句柄并不意味着可以写入正文。
pub(in crate::server) fn changes(dir: &File, item: &Item) -> io::Result<BTreeMap<String, Option<Vec<u8>>>> {
    let folder = item.value["folder"].as_str().ok_or_else(invalid)?;
    let descriptor_raw = descriptor_bytes(dir, item)?;
    let descriptor = descriptor(descriptor_raw.as_deref(), item)?;
    let publication = Publication { dir, descriptor: descriptor.as_ref(), original_config: item.value["configEncoding"].as_str() };
    // 先构造完整候选，任何单项失败都不把半套对象交给发布者。
    let config = publication.bytes(CONFIG, &item.value["config"])?;
    let catalog = publication.bytes(CATALOG, &item.value["catalog"])?;
    let game = Game::from_bytes(folder, &config).map_err(|_| invalid())?;
    let _catalog = json_object(&catalog)?;
    verify_contents(&publication, &game, item)?;
    // 交付单只随已登记的包发布；本地包既不补造交付单，也不安排删除。
    let mut files = BTreeMap::from([(CONFIG.into(), Some(config)), (CATALOG.into(), Some(catalog))]);
    if let Some(raw) = descriptor_raw {
        files.insert(DESCRIPTOR.into(), Some(raw));
    }
    Ok(files)
}
