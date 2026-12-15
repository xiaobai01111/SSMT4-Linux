//! 按同一提交的 Git 树逐个核对索引和成员。未变更的文件直接复用本机原文。
use super::{Candidate, Distribution, INDEX, Publication, ResourceVersion, Source, State, Verified, invalid, validate_candidate};
use crate::server::filesystem::runtime::release::{Files, bundled_files, content};
use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY, SHA256};
use std::io;

// SHA-1 在这里只用于识别传统 Git 仓库的 blob；本机快照始终使用 SHA-256。
fn matches(object: &str, bytes: &[u8]) -> bool {
    let algorithm = match object.len() {
        40 => &SHA1_FOR_LEGACY_USE_ONLY,
        64 => &SHA256,
        _ => return false,
    };
    // Git 对象名同时覆盖类型、十进制字节数、NUL 分隔符和原文。
    let mut hash = Context::new(algorithm);
    hash.update(format!("blob {}\0", bytes.len()).as_bytes());
    hash.update(bytes);
    let actual = hash.finish();
    let hex: String = actual.as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    hex == object
}

struct Reader<'a, S> {
    source: &'a S,
    local: &'a Files,
}

impl<S: Source> Reader<'_, S> {
    // 只有入口缺失才算旧仓库。索引已引用的任何成员缺失都须终止本次同步。
    fn module(&self, name: &str, limit: usize) -> io::Result<Vec<u8>> {
        let object =
            self.source.runtime_object(&format!("Runtime/{name}"))?.ok_or_else(|| invalid(format!("固定提交缺少 Runtime/{name}")))?;
        self.blob(name, &object, limit).map_err(|error| io::Error::new(error.kind(), format!("读取运行模块 {name} 失败：{error}")))
    }

    fn blob(&self, name: &str, object: &str, limit: usize) -> io::Result<Vec<u8>> {
        // 本机文件与远端原文共用预算，不能借复用分支绕过总大小限制。
        let local = self.local.get(name).map(String::as_bytes);
        if let Some(raw) = local.filter(|raw| raw.len() <= limit && matches(object, raw)) {
            return Ok(raw.to_vec());
        }
        let path = format!("Runtime/{name}");
        // 原文服务器与树接口分离，确认返回的正文属于本轮选择的对象。
        let raw = self.source.read_runtime(&path, limit)?;
        if raw.len() > limit || !matches(object, &raw) {
            return Err(invalid(format!("{path} 的大小或内容与固定提交的 Git 对象不一致")));
        }
        Ok(raw)
    }
}

// 一轮比较只读取一次本机选择，保存时再次核对它的修订号。
pub(super) struct Offer {
    pub(super) local: Option<State>,
    pub(super) version: ResourceVersion,
    candidate: Option<Verified>,
}

impl Offer {
    pub(super) fn fetch(source: &impl Source, host: &Distribution, commit: &str) -> io::Result<Option<Self>> {
        let Some(object) = source.runtime_object(INDEX)? else { return Ok(None) };
        let (local, active) = State::selection(host)?;
        let files = match active {
            Some(active) => active.files,
            None => bundled_files()?,
        };
        let reader = Reader { source, local: &files };
        let raw = reader.blob("sources.toml", &object, super::super::manifest::FULL_LIMIT)?;
        let version = Candidate::peek_version(&raw)?;
        let mut offer = Self { local, version, candidate: None };
        // 版本只作为下限。相同版号也要看所有已登记模块，删除、改名和新增均会影响内容摘要。
        if version >= host.version() && offer.local.as_ref().is_none_or(|state| state.permits_version(version)) {
            let candidate = Candidate::fetch_pinned(host, (commit, raw), |name, limit| reader.module(name, limit))?;
            if candidate.content != content(&files) {
                offer.candidate = Some(candidate);
            }
        }
        Ok(Some(offer))
    }

    // 被撤销的内容仍可在独立检查中查看。
    pub(super) fn held(&self) -> bool {
        self.candidate.as_ref().is_some_and(|candidate| self.local.as_ref().is_some_and(|state| state.held(candidate)))
    }

    // 只有独立检查并明确确认的操作能重新应用已撤销内容。普通更新和恢复均跳过它。
    pub(super) fn publication(&mut self, host: &Distribution, manual: bool) -> io::Result<Option<Publication>> {
        if !manual && self.held() {
            return Ok(None);
        }
        let Some(candidate) = self.candidate.take() else { return Ok(None) };
        validate_candidate(&candidate)?;
        let revision = self.local.as_ref().map_or(0, State::revision);
        Ok(Some(Publication { host: host.clone(), candidate, revision, manual }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    // 夹具使用 Git 对 hello 换行文本计算的两种对象名，统计实际请求次数。
    const SHA1: &str = "ce013625030ba8dba906f756967f9e9ca394464a";
    const SHA256_ID: &str = "2cf8d83d9ee29543b34a87727421fdecb7e3f3a183d337639025de576db9ebb4";

    struct Fixture(Cell<usize>);
    impl Source for Fixture {
        fn read_header_3_lines(&self, _: &str) -> io::Result<Vec<u8>> {
            panic!("不需要查询普通清单")
        }
        fn read_full_file(&self, _: &str) -> io::Result<Vec<u8>> {
            panic!("仅允许读取运行模块")
        }
        fn read_runtime(&self, _: &str, _: usize) -> io::Result<Vec<u8>> {
            let requests = self.0.get();
            self.0.set(requests + 1);
            Ok(b"hello\n".to_vec())
        }
    }

    #[test]
    fn verifies_git_blob_ids_before_reusing_or_installing_bytes() -> io::Result<()> {
        let source = Fixture(Cell::new(0));
        let local = Files::from([("a.toml".into(), "hello\n".into())]);
        let reader = Reader { source: &source, local: &local };
        for object in [SHA1, SHA256_ID] {
            assert_eq!(reader.blob("a.toml", object, 6)?, b"hello\n");
        }
        assert_eq!(source.0.take(), 0);
        assert_eq!(reader.blob("b.toml", SHA1, 6)?, b"hello\n");
        assert_eq!(source.0.take(), 1);
        // 固定提交返回了其他内容或超出剩余预算时拒绝，不能用本机旧文兜底。
        assert!(reader.blob("a.toml", &"a".repeat(40), 6).is_err());
        assert!(reader.blob("b.toml", SHA1, 5).is_err());
        Ok(())
    }
}
