//! 从同一个普通文件描述符获取配置值、原字节和恢复授权见证。

use super::{files::pin_file, raw_file, value};
use crate::server::{
    config::{Scope, Settings, read_home_game_fields, read_settings},
    filesystem::FileMark,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{File, Metadata},
    io::{self, Read},
    os::unix::fs::MetadataExt,
};

// 仅有此前缀才允许把无法解析的原件移入私有保全，其他读错保持阻断。
const CORRUPTED: &str = "cfg1:corrupted:";

pub(in crate::server::metadata) fn corrupted_witness(witness: &str) -> bool {
    witness.starts_with(CORRUPTED)
}

// 同一读取得到两份凭据：完整原字节供保全，公开投影供差异报告。
pub(super) struct Live {
    pub(super) bytes: Vec<u8>,
    pub(super) witness: String,
    pub(super) fields: io::Result<Settings>,
    pub(super) projection: Option<Value>,
    pub(super) mark: FileMark,
}

impl Live {
    pub(super) fn is_corrupted(&self) -> bool {
        corrupted_witness(&self.witness)
    }

    // 只有明确缺失返回 None；读失败不产生授权，格式损坏则保全实际读到的原字节。
    pub(super) fn observe(parent: &File, name: &OsStr, scope: Scope<'_>) -> io::Result<Option<Self>> {
        // 投影解析与见证共享同一组字节，不因并发替换而跨文件取值。
        let Some((bytes, mark, meta)) = read_bytes(parent, name)? else { return Ok(None) };
        let fields = parse_fields(scope, &bytes);
        let projection = fields.as_ref().ok().and_then(|fields| value(scope, fields));
        let mut hash = source_hash(parent, &mark, &meta)?;
        // 可读原件忽略不相关值；损坏原件则将授权固定到读到的完整字节。
        match &fields {
            Ok(_) => {
                hash.update(b"\x00");
                hash.update(serde_json::to_vec(&projection)?);
            }
            Err(_) => {
                hash.update(b"\x01");
                hash.update(&bytes);
            }
        }
        let prefix = if fields.is_err() && malformed_document(scope, &bytes) { CORRUPTED } else { "cfg1:" };
        let witness = format!("{prefix}{}", crate::checksum::hex(hash.finalize()));
        Ok(Some(Self { bytes, witness, fields, projection, mark }))
    }
}

fn source_hash(parent: &File, mark: &FileMark, meta: &Metadata) -> io::Result<Sha256> {
    let directory = parent.metadata()?;
    let mut hash = Sha256::new();
    // 即使两个目录硬链接同一文件，选择也只授权报告中确认的父目录。
    hash.update(directory.dev().to_le_bytes());
    hash.update(directory.ino().to_le_bytes());
    hash.update(mark.identity.0.to_le_bytes());
    hash.update(mark.identity.1.to_le_bytes());
    hash.update(meta.mode().to_le_bytes());
    // inode 可被重用。有出生时间时允许原件上的无关编辑；否则宁可要求重新确认。
    if let Some(birth) = meta.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) {
        hash.update(b"B");
        hash.update(birth.as_nanos().to_le_bytes());
    } else {
        hash.update(b"C");
        hash.update(mark.changed.0.to_le_bytes());
        hash.update(mark.changed.1.to_le_bytes());
    }
    Ok(hash)
}

// 备份和旧档案只需要解析结果，不计算活动文件的授权摘要。
pub(super) fn read_fields(parent: &File, name: &OsStr, scope: Scope<'_>) -> io::Result<Option<Settings>> {
    read_bytes(parent, name)?.map(|(bytes, _, _)| parse_fields(scope, &bytes)).transpose()
}

pub(super) fn read_bytes(parent: &File, name: &OsStr) -> io::Result<Option<(Vec<u8>, FileMark, Metadata)>> {
    let Some(mut file) = raw_file(parent, name)? else { return Ok(None) };
    let mark = FileMark::capture(&file)?;
    let meta = file.metadata()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    // 再以名字固定目录项，既核对 inode，也防止给读取期间变化的内容生成见证。
    // 原句柄保留到核对结束，不会追随打开过程中出现的链接。
    let named = pin_file(parent, name)?.as_ref().map(FileMark::capture).transpose()?;
    if named.as_ref() != Some(&mark) {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "配置文件在读取期间发生变化"));
    }
    Ok(Some((bytes, mark, meta)))
}

fn parse_fields(scope: Scope<'_>, bytes: &[u8]) -> io::Result<Settings> {
    let text = std::str::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    match scope {
        Scope::Global => read_home_game_fields(text),
        Scope::Game(_) => read_settings(scope, text).map(|(fields, _)| fields),
    }
}

// 单纯解析失败不能证明归属；版本和作用域无歧义才允许恢复损坏原件。
fn malformed_document(scope: Scope<'_>, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return scope == Scope::Global;
    }
    if let Some(body) = bytes.strip_prefix(crate::server::config::validation::header(scope).as_bytes()) {
        return damaged_toml(bytes, body);
    }
    if !matching_headers(scope, bytes) {
        return false;
    }
    // 正文完整但未通过业务校验或迁移时，不能授权用公开字段替换原件。
    std::str::from_utf8(bytes).map_or(true, |text| crate::server::config::validation::read_document(scope, text).is_err())
}

// 只有当前写入器生成的单行简单键能证明损坏文件的归属。可正常解析的其他 TOML
// 结构可能来自新版程序，不能把字段类型不支持当成允许恢复的截断现场。
fn damaged_toml(bytes: &[u8], body: &[u8]) -> bool {
    if toml::from_slice::<toml::Table>(bytes).is_ok() {
        return false;
    }
    body.split(|&b| b == b'\n').all(unambiguous_field)
}

fn unambiguous_field(line: &[u8]) -> bool {
    let line = line.trim_ascii();
    if line.is_empty() {
        return true;
    }
    // 归属头不能重复、缺值、部分截断，遇到带引号的键或子表也不猜测。
    let key = line.split(|&b| b == b'=').next().unwrap_or_default().trim_ascii();
    !b"version".starts_with(key) && !b"game_id".starts_with(key) && key.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn matching_headers(scope: Scope<'_>, bytes: &[u8]) -> bool {
    let mut version = None;
    let mut game_id = None;
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        // 只剥去已结束行上的 CRLF，避免把残缺的最后一行当成有效头。
        let line = line.strip_suffix(b"\n").map_or(line, |line| line.strip_suffix(b"\r").unwrap_or(line));
        if !record_header(line, (&mut version, &mut game_id)) {
            return false;
        }
    }
    let expected = match scope {
        Scope::Global => None,
        Scope::Game(id) => Some(id.as_bytes()),
    };
    version.is_some() && game_id == expected
}

// 严格识别头行，不接受裸键或重复键；坏的正文不能掩盖文件归属不明。
fn record_header<'a>(line: &'a [u8], (version, game_id): (&mut Option<&'a [u8]>, &mut Option<&'a [u8]>)) -> bool {
    if matches!(line, b"version" | b"game_id") {
        return false;
    }
    if let Some(value) = line.strip_prefix(b"version=") {
        return version.replace(value).is_none() && matches!(value, b"1" | b"2");
    }
    line.strip_prefix(b"game_id=").is_none_or(|id| game_id.replace(id).is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const GLOBAL: &str = "global.conf";

    #[test]
    fn damaged_toml_requires_an_unambiguous_scope() {
        let broken = b"version = 3\ngame_id = \"demo\"\nquality = \"trunca";
        assert!(malformed_document(Scope::Game("demo"), broken));
        assert!(!malformed_document(Scope::Game("other"), broken));
        assert!(!malformed_document(Scope::Global, broken));
        assert!(malformed_document(Scope::Global, b"version = 3\nlanguage = \"fr\","));
        // 完整但不受支持的结构、第二个头和有歧义的半个头不能授权覆盖。
        for tail in ["theme = 12", "game_i", "game_id = ", "version = 3", "[nested]\nitem = "] {
            assert!(!malformed_document(Scope::Global, format!("version = 3\n{tail}").as_bytes()));
        }
    }

    #[test]
    fn empty_home_projection_ignores_preferences_but_binds_its_parent() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let parent = File::open(directory.path())?;
        let path = directory.path().join(GLOBAL);
        // 关联字段未变，主题或语言的变化不应使绑定失效。
        fs::write(&path, b"version=2\ntheme=dark\n")?;
        fs::hard_link(&path, other.path().join(GLOBAL))?;
        let original = Live::observe(&parent, GLOBAL.as_ref(), Scope::Global)?.unwrap();
        fs::write(&path, b"version=2\ntheme=light\nlanguage=ignored!\n")?;
        let updated = Live::observe(&parent, GLOBAL.as_ref(), Scope::Global)?.unwrap();
        let stable = fs::metadata(&path)?.created().is_ok() || original.mark.changed == updated.mark.changed;
        assert_eq!(updated.witness == original.witness, stable);
        let other = Live::observe(&File::open(other.path())?, GLOBAL.as_ref(), Scope::Global)?.unwrap();
        assert_ne!(other.witness, updated.witness);
        Ok(())
    }

    #[test]
    fn invalid_utf8_binds_raw_bytes_but_a_nonregular_target_is_unreadable() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let parent = File::open(directory.path())?;
        let path = directory.path().join(GLOBAL);
        let observe = || Live::observe(&parent, GLOBAL.as_ref(), Scope::Global);
        assert!(observe()?.is_none());
        // 逐次写入不同非法字节，不能因两个解析错误同类而复用见证。
        let replace = |bytes: &[u8]| fs::write(&path, bytes);
        replace(b"\xff")?;
        let original = observe()?.unwrap();
        assert_eq!(original.fields.unwrap_err().kind(), io::ErrorKind::InvalidData);
        replace(b"\xfe")?;
        let updated = observe()?.unwrap();
        assert_ne!(updated.witness, original.witness);
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert!(observe().is_err());
        Ok(())
    }
}
