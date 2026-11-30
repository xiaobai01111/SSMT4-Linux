//! 活动资源清单将稳定的导入器 ID 绑定到游戏；资源库条目不能启动游戏。

use super::invalid;
use crate::server::{
    filesystem::{descriptor, open_existing},
    game_install::manifest::valid_id,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const SOURCE_LIMIT: u64 = 1024 * 1024;

/// 只有带游戏 ID 的来源进入设置快照和启动路径。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Importer {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub game_id: String,
}

#[derive(Deserialize)]
struct Sources {
    sources: Vec<Source>,
}

#[derive(Deserialize)]
struct Source {
    id: String,
    name: String,
    repo: String,
    game_id: Option<String>,
    provider: Option<String>,
    assets: Option<Assets>,
}

#[derive(Deserialize)]
struct Assets {
    x86_64: Option<Vec<String>>,
}

/// 下载只使用活动清单中的仓库及附件名，不接收桌面传入的地址。
pub(super) struct PackageSource {
    pub id: String,
    pub repo: String,
    pub patterns: Vec<String>,
}

fn valid_repo(repo: &str) -> bool {
    // 活动来源提供的是 GitHub owner/name，不是 URL 或任意相对路径。
    repo.split_once('/').is_some_and(|(owner, name)| valid_repo_part(owner) && valid_repo_part(name))
}

// 不允许代表当前目录或父目录的段，防止仓库地址归一化到其他位置。
fn valid_repo_part(part: &str) -> bool {
    !part.is_empty() && !matches!(part, "." | "..") && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

// 在筛掉通用条目之前检查全部行，损坏的分发清单不能部分生效。
fn validate_source(source: &Source) -> io::Result<()> {
    if !valid_id(&source.id) || source.name.trim().is_empty() || !valid_repo(&source.repo) {
        return Err(invalid(format!("来源 {:?} 的 ID、名称或仓库无效。", source.id)));
    }
    Ok(())
}

fn validate_mappings(sources: &[Source]) -> io::Result<()> {
    let mut ids = HashSet::new();
    let mut games = HashSet::new();
    for source in sources {
        validate_source(source)?;
        // 通用资源库也占用导入器 ID，不能与同名游戏导入器并存。
        if !ids.insert(source.id.as_str()) {
            return Err(invalid(format!("导入器 ID 重复：{}。", source.id)));
        }
        let Some(game_id) = source.game_id.as_deref() else {
            continue;
        };
        // 游戏只能关联一个活动导入器，不根据清单顺序选择冲突项。
        if !valid_id(game_id) {
            return Err(invalid(format!("导入器 {} 的 game_id 无效。", source.id)));
        }
        if !games.insert(game_id) {
            return Err(invalid(format!("游戏 {game_id} 重复登记了导入器。")));
        }
    }
    Ok(())
}

fn parse_sources(bytes: &[u8]) -> io::Result<Vec<Source>> {
    let Sources { sources } = toml::from_slice(bytes).map_err(io::Error::other)?;
    validate_mappings(&sources)?;
    Ok(sources)
}

pub(super) fn parse_importers(bytes: &[u8]) -> io::Result<Vec<Importer>> {
    // 保留清单顺序与字符串所有权，桌面和启动器看到同一份映射。
    Ok(parse_sources(bytes)?
        .into_iter()
        .filter_map(|source| Some(Importer { id: source.id, name: source.name, repo: source.repo, game_id: source.game_id? }))
        .collect())
}

fn read_sources(directory: &Path) -> io::Result<Vec<u8>> {
    // 每次从活动目录打开当前清单；同步资源后无需重新启动桌面。
    let dir = open_existing(directory)?;
    // 从已打开的目录定位清单，拒绝文件链接，也不阻塞等待管道的另一端。
    let mut options = File::options();
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let options = options.read(true);
    let file = options.open(descriptor(&dir).join("sources.toml"))?;
    // 打开后再查类型，确保校验与读取使用同一个文件。
    if !file.metadata()?.is_file() {
        return Err(invalid("配置必须是普通文件。"));
    }
    // 即使文件在读取中增长，读入的字节数也不能超过预算探针。
    let mut bytes = Vec::new();
    file.take(SOURCE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > SOURCE_LIMIT {
        return Err(invalid("配置超过 1 MiB。"));
    }
    Ok(bytes)
}

fn importer_directory(data_dir: &Path) -> std::path::PathBuf {
    crate::development_resources().map_or_else(|| data_dir.join("resource/3DMigoto"), |root| root.join("3DMigoto"))
}

pub(super) fn importers(data_dir: &Path) -> io::Result<Vec<Importer>> {
    let directory = importer_directory(data_dir);
    // 尚未同步等价于没有已登记来源；损坏和无权限不能被当作空清单。
    match read_sources(&directory).and_then(|bytes| parse_importers(&bytes)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && crate::development_resources().is_none() => Ok(Vec::new()),
        result => result.map_err(|error| invalid(format!("无法读取 3DMigoto 来源 {}：{error}", directory.join("sources.toml").display()))),
    }
}

fn asset_pattern(pattern: &str) -> bool {
    // 固定字面附件名；占位符替换后仍必须是单个 URL 路径分量。
    // 额外的 `{tag}` 会落入字面部分并被拒绝，确保标签只替换一次。
    pattern.ends_with(".zip")
        && pattern.split_once("{tag}").is_some_and(|(prefix, suffix)| {
            prefix.len() + suffix.len() <= 127
                && prefix.bytes().chain(suffix.bytes()).all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
        })
}

impl Source {
    fn into_package(self) -> io::Result<PackageSource> {
        // 兼容仅含映射的旧清单，但未声明分发规则的来源不能下载。
        // 任一模式无效即停用整个下载来源，避免悄悄改变候选附件的优先级。
        let patterns = self
            .assets
            .and_then(|assets| assets.x86_64)
            .filter(|patterns| {
                self.provider.as_deref() == Some("github_releases") && !patterns.is_empty() && patterns.iter().all(|p| asset_pattern(p))
            })
            .ok_or_else(|| invalid(format!("3DMigoto 来源 {} 不支持 GitHub ZIP 发行附件。", self.id)))?;
        Ok(PackageSource { id: self.id, repo: self.repo, patterns })
    }
}

pub(super) fn package(data_dir: &Path, id: &str) -> io::Result<PackageSource> {
    if !valid_id(id) {
        return Err(invalid("3DMigoto 来源 ID 无效。"));
    }
    let directory = importer_directory(data_dir);
    let bytes =
        read_sources(&directory).map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", directory.join("sources.toml").display())))?;
    parse_sources(&bytes)?
        .into_iter()
        .find(|source| source.id == id)
        .ok_or_else(|| invalid(format!("未登记的 3DMigoto 来源：{id}。")))?
        .into_package()
}
