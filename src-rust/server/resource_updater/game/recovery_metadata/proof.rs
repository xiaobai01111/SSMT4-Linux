//! 包内正文只做流式校验。还原不能重新计算交付单或把部分正文冒充完整包。

use super::{CATALOG, CONFIG, FILE_LIMIT, File, Game, Package, Value, configuration, files, invalid, io, model};
use serde_json::Map;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, ffi::OsStr, io::Read};

pub(super) struct FileProof {
    size: usize,
    sha256: String,
}

// 媒体用通用读取上限和签名识别；交付正文只能使用描述符声明的大小。
enum Body {
    Media,
    Data(usize),
}

// 媒体签名恰好读取后续需要入摘要的前缀；其他已登记正文直接流式读取。
fn signature(path: &str, file: &mut File, header: &mut [u8]) -> io::Result<()> {
    file.read_exact(header)?;
    model::validate_data(path, header).map_err(|_| invalid())
}

// 读期间文件仍可能增长：摘要完成后核对读取量与最初打开的文件长度。
fn hash_data(dir: &File, path: &str, body: Body) -> io::Result<FileProof> {
    let (parent, name) = files::parent(dir, path, false)?;
    let mut file = configuration::raw_file(&parent, OsStr::new(name))?.ok_or_else(invalid)?;
    let length = file.metadata()?.len();
    let (limit, verify_signature) = match body {
        Body::Media => (FILE_LIMIT, true),
        Body::Data(size) => (size, false),
    };
    if length > limit as u64 {
        return Err(invalid());
    }
    let mut hash = Sha256::new();
    let read_header = if verify_signature {
        let mut header = [0; 12];
        let header = &mut header[..length.min(12) as usize];
        signature(path, &mut file, header)?;
        hash.update(&*header);
        header.len() as u64
    } else {
        0
    };
    // 多读一个字节即可发现正文增长，没有按未受信的长度分配内存。
    let budget = limit as u64 - read_header + 1;
    let mut body = file.take(budget);
    crate::checksum::update(&mut body, &mut hash)?;
    if read_header + (budget - body.limit()) != length {
        return Err(invalid());
    }
    Ok(FileProof { size: length as usize, sha256: crate::checksum::hex(hash.finalize()) })
}

pub(super) fn media(dir: &File, game: &Game) -> io::Result<BTreeMap<String, FileProof>> {
    game.entries().filter(|path| *path != CATALOG).map(|path| Ok((path.to_owned(), hash_data(dir, path, Body::Media)?))).collect()
}

// 恢复点只保存各媒体的摘要，大小用于与交付描述符独立核对。
pub(super) fn media_value(media: BTreeMap<String, FileProof>) -> Value {
    Value::Object(media.into_iter().map(|(path, proof)| (path, Value::String(proof.sha256))).collect::<Map<_, _>>())
}

// 启停和正常写者只读取配置登记的媒体。完整正文另在离线发布前核对。
pub(super) fn verify_media(descriptor: &Package, media: &BTreeMap<String, FileProof>) -> io::Result<()> {
    for (path, actual) in media {
        let entry = descriptor.files.iter().find(|entry| &entry.path == path).ok_or_else(invalid)?;
        verify_entry(entry, actual)?;
    }
    Ok(())
}

fn verify_entry(expected: &model::DataFile, actual: &FileProof) -> io::Result<()> {
    if actual.size != expected.size || actual.sha256 != expected.sha256 {
        return Err(invalid());
    }
    Ok(())
}

// 图片已由恢复投影校验，同一批次不重复读取它们；其余交付正文只验证、不归档。
pub(super) fn verify_body(dir: &File, descriptor: &Package, media: &BTreeMap<String, FileProof>) -> io::Result<()> {
    verify_media(descriptor, media)?;
    descriptor
        .files
        .iter()
        .filter(|entry| !matches!(entry.path.as_str(), CONFIG | CATALOG))
        .filter(|entry| !media.contains_key(&entry.path))
        .try_for_each(|entry| verify_entry(entry, &hash_data(dir, &entry.path, Body::Data(entry.size))?))
}

// 原配置带注释时也可能含认证参数，完整字节只在能安全保存时保留。
fn private_comment(word: &str) -> bool {
    let word = word.trim_matches(['\'', '"', '(', ')', '[', ']', '<', '>']);
    configuration::credential_url(word)
        || configuration::credential_key(word)
        || word.split_once(['=', ':']).is_some_and(|(key, _)| configuration::credential_key(key))
}

// 配置字段已另外验证；保留发货字节前也过滤注释中显眼的认证赋值。
pub(super) fn safe_config_encoding(raw: &str) -> bool {
    !raw.lines().filter_map(|line| line.split_once('#').map(|(_, comment)| comment)).flat_map(str::split_whitespace).any(private_comment)
}

// 发布器输出 JSON 的缩进及换行是交付摘要的一部分，任一候选都必须通过原摘要。
pub(super) fn signed_json(value: &Value, matches: impl Fn(&[u8]) -> bool) -> io::Result<Vec<u8>> {
    let mut compact = serde_json::to_vec(value)?;
    if matches(&compact) {
        return Ok(compact);
    }
    compact.push(b'\n');
    if matches(&compact) {
        return Ok(compact);
    }
    let mut bytes = serde_json::to_vec_pretty(value)?;
    if matches(&bytes) {
        return Ok(bytes);
    }
    bytes.push(b'\n');
    if matches(&bytes) {
        return Ok(bytes);
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "The original signed game metadata bytes cannot be reconstructed"))
}
