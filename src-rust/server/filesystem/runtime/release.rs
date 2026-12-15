//! 从固定提交的 sources.toml 组装完整快照。文件内容决定是否更新，记录摘要固定本机选择。
mod session;
mod storage;

pub(crate) use session::pass_selection;
pub use session::{LEGACY_SELECTION_ENV, SELECTION_ENV, Session, export, legacy_warning};
pub(in crate::server::filesystem::runtime) use session::{candidate_value, selected, session};

use super::{Declarations, Index, LIMIT, Snapshot, decode_declaration, read_bytes};
use crate::server::resource_version::ResourceVersion;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io,
    path::PathBuf,
    sync::Arc,
};

const INDEX: &str = "sources.toml";
// 只有主程序支持新声明契约后才推进 ABI。资源的发行版本另行比较。
pub(super) const ABI: u32 = 1;
const TOTAL: u64 = 8 << 20;

pub(crate) type Files = BTreeMap<String, String>;

// 安装包及远端共用索引约束，信任策略仍只允许从安装目录读取。
#[derive(Clone)]
// 随包资源确定主程序需要的模块和版本下限。
pub(crate) struct Distribution {
    version: ResourceVersion,
    required: BTreeSet<String>,
}

impl Distribution {
    pub(crate) fn load() -> io::Result<Self> {
        let root = Declarations::bundled()?;
        let index = bundled_index(&root)?;
        let version = index.version.unwrap_or(ResourceVersion::Legacy(0));
        Ok(Self { version, required: index.modules.into_keys().collect() })
    }

    pub(crate) fn configured(&self) -> bool {
        matches!(self.version, ResourceVersion::SemVer(_))
    }

    pub(crate) fn version(&self) -> ResourceVersion {
        self.version
    }
}

// 旧版磁盘记录内嵌的校验数据仅用于读取既有快照，不再从仓库请求。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyRelease {
    version: ResourceVersion,
    abi: u32,
    files: BTreeMap<String, FileSeal>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// 候选文件按固定大小和 SHA-256 验证后才交给业务解码器。
struct FileSeal {
    size: u64,
    sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
// 新记录固定来源提交与文件原文；整份记录的字节用于预览、会话选择及落盘。
pub(crate) struct Candidate {
    #[serde(default, alias = "signed", skip_serializing_if = "Option::is_none")]
    delivery: Option<String>,
    commit: Option<String>,
    files: Files,
}

// 从预览到落盘使用同一份完整记录，摘要固定它的内容。
pub(crate) struct Verified {
    pub(crate) digest: String,
    pub(crate) version: ResourceVersion,
    pub(crate) content: String,
    pub(crate) files: Files,
    record: Vec<u8>,
    snapshot: Arc<Snapshot>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn check_digest(text: &str) -> io::Result<()> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Err(invalid("Runtime 快照的 SHA-256 摘要无效"));
    }
    Ok(())
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
}

impl LegacyRelease {
    fn verify(&self, version: ResourceVersion, files: &Files) -> io::Result<()> {
        if self.abi != ABI || self.version != version || self.files.len() != files.len() {
            return Err(invalid("旧 Runtime 快照的成员、版本或协议不一致"));
        }
        for (path, seal) in &self.files {
            let raw = files.get(path).ok_or_else(|| invalid("旧 Runtime 快照缺少文件"))?;
            if raw.len() as u64 != seal.size || sha256(raw.as_bytes()) != seal.sha256 {
                return Err(invalid("旧 Runtime 快照的文件摘要不匹配"));
            }
        }
        Ok(())
    }
}

// 比较文件名与文件原文。固定长度摘要按路径排序，不包含提交号、记录格式及本机路径。
pub(crate) fn content(files: &Files) -> String {
    let mut hash = Sha256::new();
    for (path, raw) in files {
        hash.update(Sha256::digest(path.as_bytes()));
        hash.update(Sha256::digest(raw.as_bytes()));
    }
    hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

// 在线读取和磁盘恢复均从入口取得版本，不根据来源提交推导显示版号。
fn index_version(raw: &[u8]) -> io::Result<(Index, ResourceVersion)> {
    check_size(raw.len())?;
    let index: Index = decode_declaration(raw)?;
    index.check()?;
    if index.modules.len() > 127 {
        return Err(invalid("Runtime 索引模块过多"));
    }
    let version = index.version.ok_or_else(|| invalid("Runtime 索引缺少版本号"))?;
    Ok((index, version))
}

// 每份声明都必须非空，模块和入口共享单文件上限。
fn check_size(size: usize) -> io::Result<()> {
    if !(1..=LIMIT).contains(&(size as u64)) {
        return Err(invalid("Runtime 文件大小无效"));
    }
    Ok(())
}

// 索引是唯一的成员列表。逐项扣减预算，不允许未登记文件混入快照。
fn collect_files(index: &Index, raw: Vec<u8>, mut file: impl FnMut(&str, usize) -> io::Result<Vec<u8>>) -> io::Result<Files> {
    // 索引已按单文件上限检查，包含在整套快照的预算中。
    let mut budget = TOTAL as usize - raw.len();
    let mut files = Files::from([(INDEX.to_owned(), String::from_utf8(raw).map_err(io::Error::other)?)]);
    for path in index.modules.values() {
        let bytes = file(path, budget.min(LIMIT as usize))?;
        check_size(bytes.len())?;
        budget = budget.checked_sub(bytes.len()).ok_or_else(|| invalid("Runtime 模块超过总大小上限"))?;
        files.insert(path.clone(), String::from_utf8(bytes).map_err(io::Error::other)?);
    }
    Ok(files)
}

// 首次更新或回滚到随包内容时，直接复用本地已安装文件。
pub(crate) fn bundled_files() -> io::Result<Files> {
    let root = Declarations::bundled()?;
    let raw = root.read_path(INDEX, LIMIT)?;
    let (index, _) = index_version(&raw)?;
    collect_files(&index, raw, |path, limit| root.read_path(path, limit as u64))
}

impl Candidate {
    // 允许探测旧版号，准备安装时再核验宿主下限。
    pub(crate) fn peek_version(bytes: &[u8]) -> io::Result<ResourceVersion> {
        Ok(index_version(bytes)?.1)
    }

    // 校验全部相对路径和宿主兼容性后才请求成员。
    pub(crate) fn fetch_pinned(
        host: &Distribution,
        (commit, raw): (&str, Vec<u8>),
        file: impl FnMut(&str, usize) -> io::Result<Vec<u8>>,
    ) -> io::Result<Verified> {
        let commit = Some(verified_commit(commit)?);
        let (index, version) = index_version(&raw)?;
        host.check(&index, version)?;
        let files = collect_files(&index, raw, file)?;
        let candidate = Self { delivery: None, commit, files };
        // 保存固定提交及原文，避免在离线读取时重新查询远端。
        let record = toml::to_string(&candidate).map_err(io::Error::other)?.into_bytes();
        candidate.verified(host, record)
    }

    // 语义校验助手、离线启动和回滚都核对索引、每个成员和完整记录。
    pub(crate) fn decode_verified(host: &Distribution, record: Vec<u8>) -> io::Result<Verified> {
        check_record_size(&record)?;
        let candidate: Self = toml::from_slice(&record).map_err(io::Error::other)?;
        // 只有最早的本机记录可能没有提交号，此时还必须核对内嵌的文件校验表。
        if let Some(commit) = &candidate.commit {
            verified_commit(commit)?;
        } else if candidate.delivery.is_none() {
            return Err(invalid("Runtime 快照缺少来源提交"));
        }
        candidate.verified(host, record)
    }

    // 保留磁盘原文的摘要。读取既有 TOML 不会重新序列化或改变其身份。
    pub(crate) fn read(dir: &File, digest: &str, host: &Distribution) -> io::Result<Verified> {
        check_digest(digest)?;
        let record = read_bytes(dir, &format!("{digest}.toml"), TOTAL)?;
        if sha256(&record) != digest {
            return Err(invalid("本地 Runtime 快照身份已经变化"));
        }
        Self::decode_verified(host, record)
    }
}

impl Distribution {
    // 可以扩展索引，但不能删掉当前程序依赖的逻辑模块。
    fn check(&self, index: &Index, version: ResourceVersion) -> io::Result<()> {
        if !self.configured() || version < self.version() {
            return Err(invalid("Runtime 索引低于当前随包版本或随包索引缺少版本"));
        }
        if !self.required.iter().all(|name| index.modules.contains_key(name)) {
            return Err(invalid("Runtime 索引缺少随包要求的模块"));
        }
        Ok(())
    }
}

impl Candidate {
    // 一次构造同时确定活动文件身份、跨提交内容身份和进程内只读视图。
    fn verified(self, host: &Distribution, record: Vec<u8>) -> io::Result<Verified> {
        check_record_size(&record)?;
        let raw = self.files.get(INDEX).ok_or_else(|| invalid("Runtime 快照缺少 sources.toml"))?;
        let (index, version) = index_version(raw.as_bytes())?;
        host.check(&index, version)?;
        if index.modules.len() + 1 != self.files.len() {
            return Err(invalid("Runtime 快照和索引文件数量不一致"));
        }
        if let Some(legacy) = self.delivery {
            check_size(legacy.len())?;
            decode_declaration::<LegacyRelease>(legacy.as_bytes())?.verify(version, &self.files)?;
        }
        // 校验磁盘记录时同样逐个限制模块大小，拒绝遗漏或额外的成员。
        let snapshot = Snapshot::load(index, |path| {
            let raw = self.files.get(path).ok_or_else(|| invalid("Runtime 快照缺少登记文件"))?;
            check_size(raw.len())?;
            Ok(raw.as_bytes().to_vec())
        })?;
        Ok(Verified {
            digest: sha256(&record),
            content: content(&self.files),
            files: self.files,
            version,
            record,
            snapshot: Arc::new(snapshot),
        })
    }
}

// 外层记录引号与转义可能增加原文体积，继续受总量上限约束。
fn check_record_size(record: &[u8]) -> io::Result<()> {
    if record.len() as u64 > TOTAL {
        return Err(invalid("Runtime 快照超过保存上限"));
    }
    Ok(())
}

// 两种 Git 对象格式都接受固定长度的十六进制标识。
fn verified_commit(commit: &str) -> io::Result<String> {
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid("Runtime 来源提交标识无效"));
    }
    Ok(commit.to_ascii_lowercase())
}

impl Verified {
    // 只读子进程从标准输入取得这份完整记录，复用相同的文件和 ABI 校验。
    pub(crate) fn record(&self) -> &[u8] {
        &self.record
    }

    fn require_host(&self, host: &Distribution) -> io::Result<()> {
        let complete = host.required.iter().all(|module| self.snapshot.module_paths.contains_key(module));
        if self.version < host.version() || !complete {
            return Err(invalid("Runtime 快照与当前随包模块或版本不匹配"));
        }
        Ok(())
    }
}

pub(crate) use storage::{State, open_store};

// 依据宿主可执行文件确定安装资源根，不能被当前目录或下载源替换。
pub(super) fn bundle_location() -> io::Result<(PathBuf, bool)> {
    let (root, installed) = crate::distribution::application()?.ok_or_else(|| invalid("无法定位随包资源"))?;
    Ok((root.join("resource/Runtime"), installed))
}

pub(crate) fn bundled_root() -> io::Result<PathBuf> {
    Ok(bundle_location()?.0)
}

// 只有随包索引可以选择安装时固定的策略位置。
pub(crate) fn bundled_policy<T: DeserializeOwned>() -> io::Result<T> {
    let root = Declarations::bundled()?;
    read_policy(&root, &bundled_index(&root)?)
}

fn bundled_index(root: &Declarations) -> io::Result<Index> {
    let index: Index = decode_declaration(&root.read_path(INDEX, LIMIT)?)?;
    index.check()?;
    Ok(index)
}

fn read_policy<T: DeserializeOwned>(root: &Declarations, index: &Index) -> io::Result<T> {
    let path = index.distribution.as_deref().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "随包 Runtime 索引缺少信任声明"))?;
    decode_declaration(&root.read_path(path, LIMIT)?)
}

#[cfg(test)]
mod tests;
