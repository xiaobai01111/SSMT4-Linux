//! 游戏来源按固定提交交付纯数据，开发脚本不参与发现、下载、注册或显示。

use super::{Games, Store, git_source::Source, invalid, progress};
use crate::server::{database::Database, filesystem::open_child, metadata};
use std::{borrow::BorrowMut, collections::BTreeMap, fs::File, io, path::Path};

mod catalog;
pub(super) use catalog::{artwork, list, worktree_versions};
pub(in crate::server) use catalog::{require_resource, worktree_names};
mod files;
mod install_source;
pub(crate) use install_source::{InstallRegistration, InstallSource};
mod launcher_installer;
pub(crate) use launcher_installer::LauncherInstaller;
mod model;
pub(crate) use model::ReleaseNames;
mod recovery_files;
pub(crate) use recovery_files::{LIMIT as RECOVERY_FILE_LIMIT, RecoveryFile, RecoveryScope};
pub(in crate::server) mod recovery_metadata;
mod registry;
mod runtime;
pub(in crate::server) use runtime::{loader_bindings, runtime_environment};
mod stage;
mod version;
use version::GameVersion;

use model::{DESCRIPTOR, FILE_LIMIT};
pub(super) use model::{package_folder, remote_path};
pub(super) use registry::versions;
pub(super) use stage::cache_members;
use stage::{Candidate, Live};

// 网络与 Git 来源在读取描述符前都已固定不可变提交。
fn candidate(source: &impl Source, folder: String) -> io::Result<Candidate> {
    let path = format!("Game/{folder}/{DESCRIPTOR}");
    let bytes = source.read_game(&path, stage::descriptor_limit())?;
    Candidate::new(folder, bytes)
}

/// 仅完整的本机数据包可参与一致性比较，缺失项需要重新获取。
pub(super) fn stamps(store: &Store) -> io::Result<BTreeMap<String, String>> {
    let root = store.disk.games()?;
    let mut result = BTreeMap::new();
    for folder in files::folders(&root)? {
        if let Some(pair) = current_stamp(&root, folder)? {
            result.insert(pair.0, pair.1);
        }
    }
    Ok(result)
}

// 描述符摘要用于预览比较；只要交付文件缺失，就不能将本机版本标成相同。
fn current_stamp(root: &File, folder: String) -> io::Result<Option<(String, String)>> {
    let dir = files::directory(root, &folder)?;
    let raw = files::optional(files::read_data(&dir, DESCRIPTOR, stage::descriptor_limit()))?;
    let candidate = raw.and_then(|raw| Candidate::new(folder, raw).ok());
    // 残缺的本地游戏包不能证明这个远程候选已安装。
    match candidate {
        Some(c) if c.current(root)? => Ok(Some((c.folder, model::digest(&c.bytes)))),
        _ => Ok(None),
    }
}

/// 版本取自同一提交中经交付摘要校验的配置，是否同步仍比较整个包。
pub(super) fn preview(
    source: &impl Source,
    remote: &mut serde_json::Map<String, serde_json::Value>,
) -> io::Result<BTreeMap<String, String>> {
    let mut digests = BTreeMap::new();
    for folder in source.discover_games()? {
        let c = candidate(source, folder)?;
        let version = c.remote_version(source)?;
        remote.insert(format!("Game/{}", c.folder), serde_json::to_value(version)?);
        let fresh = model::digest(&c.bytes);
        digests.insert(c.folder, fresh);
    }
    Ok(digests)
}

/// 一个游戏包内需全部验证通过；先完成的其他包可在重试时复用。
pub(super) fn apply(source: &impl Source, store: &mut Store) -> io::Result<bool> {
    // 无活动数据根时不会打开恢复库，例如在隔离测试或临时资源树中。
    let protect = store.disk.data().is_ok() && metadata::initialized()?;
    let root = store.disk.games()?;
    let cache = store.disk.cache()?;
    let publication = ActivePublication { live: Live { root: &root, cache: &cache }, db: &mut store.db, protect };
    let changed = sync_into(source, Destination::Active(publication))?;
    adopt(store)?;
    Ok(changed)
}

/// 仅交付固定提交里的包。在新建的恢复树上没有本机缓存，每份正文都会完整下载。
pub(super) fn sync(source: &impl Source, disk: &super::Disk) -> io::Result<bool> {
    sync_into(source, Destination::Staging(&disk.games()?))
}

// 整树的每份候选都必须来自已校验暂存树；扫描报告的任何异常都阻止发布。
pub(super) fn prepare_tree_packages(root: &File) -> io::Result<Vec<(String, String, String)>> {
    let mut snapshot = metadata::Snapshot::default();
    recovery_metadata::capture(root, "local-game-package", &mut snapshot)?;
    if !snapshot.issues.is_empty() {
        return Err(invalid("无法验证待发布的游戏包元数据"));
    }
    let mut receipts = Vec::new();
    // 先记录逻辑身份，实际发布后再从活动根找同一个游戏 ID 确认。
    for item in snapshot.items {
        if let Some(change) = metadata::resources::prepare_package(&item.key, None, &item.value)? {
            let folder = item.value["folder"].as_str().ok_or_else(|| invalid("缺少待发布的游戏目录"))?;
            receipts.push((folder.into(), item.key, change));
        }
    }
    Ok(receipts)
}

// 整树接管后才确认各条凭据；空列表不应打开或创建游戏根。
pub(super) fn finish_tree_packages(disk: &super::Disk, receipts: Vec<(String, String, String)>) -> io::Result<()> {
    if receipts.is_empty() {
        return Ok(());
    }
    let root = disk.existing_games()?.ok_or_else(|| invalid("已发布的资源目录缺少游戏包"))?;
    for (folder, id, receipt) in receipts {
        let actual = game_projection(&root, &folder, &id)?;
        metadata::finish(Some(receipt), actual.as_ref())?;
    }
    Ok(())
}

// 暂存整树不借用活动缓存或旧正文；增量发布则须经过可重放的 READY 阶段。
enum Destination<'a> {
    Active(ActivePublication<'a>),
    Staging(&'a File),
}

// 活动发布绑定原有游戏根、重放缓存与登记数据库，不能混用暂存树。
struct ActivePublication<'a> {
    live: Live<'a>,
    db: &'a mut Database,
    protect: bool,
}

impl ActivePublication<'_> {
    fn deliver(&mut self, candidate: &Candidate, fetch: impl Fn(&model::DataFile) -> io::Result<Vec<u8>>) -> io::Result<bool> {
        if candidate.current(self.live.root)? {
            return Ok(false);
        }
        let receipt = self.live.install_protected(candidate, fetch, self.protect)?;
        if let Some(receipt) = receipt {
            self.confirm(candidate, receipt).map_err(metadata::unprotected)?;
        }
        Ok(true)
    }

    // 文件改名成功不代表登记成功；确认代次前先回读已提交的同一包。
    fn confirm(&mut self, candidate: &Candidate, receipt: String) -> io::Result<()> {
        let root = self.live.root;
        let game = registry::from_folder(root, &candidate.folder)?.ok_or_else(|| invalid("游戏发布后缺少登记"))?;
        registry::register(self.db, &game)?;
        let actual = game_projection(root, &candidate.folder, &candidate.package.id)?;
        metadata::finish(Some(receipt), actual.as_ref())
    }
}

// 文件夹名只用于定位，避免光凭同名目录推进其他游戏的可信头。
fn game_projection(root: &File, folder: &str, id: &str) -> io::Result<Option<serde_json::Value>> {
    let dir = files::directory(root, folder)?;
    let actual = recovery_metadata::observe(&dir, folder)?;
    Ok(actual.filter(|(key, _)| key == id).map(|(_, value)| value))
}

impl Destination<'_> {
    fn deliver(&mut self, candidate: &Candidate, fetch: impl Fn(&model::DataFile) -> io::Result<Vec<u8>>) -> io::Result<bool> {
        match self {
            Self::Active(active) => active.deliver(candidate, fetch),
            Self::Staging(root) => {
                // 整树已有独立暂存租约，包的目录归属仍须逐项检查。
                registry::check_owner(root, &candidate.folder, &candidate.package.id)?;
                let dir = open_child(root, Path::new(&candidate.folder))?;
                candidate.write_package(&dir, None, fetch)?;
                Ok(true)
            }
        }
    }
}

// 固定同一提交逐包处理；进度回执对已验证无需重下的游戏也会完成。
fn sync_into(source: &impl Source, mut destination: Destination<'_>) -> io::Result<bool> {
    let mut changed = false;
    for folder in source.discover_games()? {
        let name = format!("Game/{folder}");
        progress::current(&name);
        let c = candidate(source, folder)?;
        let fetch = |item: &model::DataFile| source.read_game(&format!("Game/{}/{}", c.folder, item.path), item.size);
        changed |= destination.deliver(&c, fetch)?;
        progress::finished(&name, None);
    }
    Ok(changed)
}

/// 全树接管先扫描实际内容再登记，不从程序工作目录补入未交付的包。
pub(in crate::server) fn adopt<D: BorrowMut<Database>>(store: &mut Store<D>) -> io::Result<()> {
    let root = store.disk.existing_games()?;
    let games = root.as_ref().map(registry::scan).transpose()?.unwrap_or_default();
    registry::reconcile(store.db.borrow_mut(), &games)?;
    let released = stage::registered(root.as_ref(), &store.disk.cache()?)?;
    // 整树接管要等自己的 ready 事务。普通登记只在确有交付点被结清时通知。
    if released && !matches!(store.games, Games::Restored) {
        crate::server::cache_management::settled(crate::server::cache_management::Source::ResourceUpdater);
    }
    Ok(())
}

/// 手工放回的已交付包，必须连同描述符里的全部数据一起还原，而非只存在一份配置。
pub(super) fn verify_returned(disk: &super::Disk) -> io::Result<()> {
    let Some(root) = disk.existing_games()? else {
        return Ok(());
    };
    let mut ids = std::collections::HashSet::new();
    for folder in files::folders(&root)? {
        let dir = files::directory(&root, &folder)?;
        let Some(raw) = files::optional(files::read_data(&dir, DESCRIPTOR, stage::descriptor_limit()))? else {
            continue;
        };
        let c = Candidate::new(folder, raw)?;
        verify_delivery(&c, &dir)?;
        if !ids.insert(c.package.id) {
            return Err(invalid("还原的游戏目录具有重复标识"));
        }
    }
    Ok(())
}

// 手工还原核对全部交付正文与类型，再查游戏配置与索引间的业务引用。
fn verify_delivery(c: &Candidate, dir: &File) -> io::Result<()> {
    for item in &c.package.files {
        let bytes = files::read_data(dir, &item.path, item.size)?;
        if !item.matches(&bytes) {
            return Err(invalid(format!("游戏 {}/{} 未完整还原", c.folder, item.path)));
        }
        model::validate_data(&item.path, &bytes)?;
    }
    c.verify_entries(dir)
}

fn seed_one(source: &File, live: &Live<'_>, folder: String) -> io::Result<()> {
    // 已有用户资源由正式更新入口接续，分发模板不覆盖自己安装的版本。
    if let Some(existing) = files::optional(files::directory(live.root, &folder))?
        && files::optional(files::read_data(&existing, "sources.toml", 1024 * 1024))?.is_some()
    {
        return Ok(());
    }
    let dir = files::directory(source, &folder)?;
    let Some(raw) = files::optional(files::read_data(&dir, DESCRIPTOR, stage::descriptor_limit()))? else {
        return Ok(());
    };
    let c = Candidate::new(folder, raw)?;
    live.install(&c, |item| files::read_data(&dir, &item.path, item.size))
}

/// 桌面启动和首页查询都经过此入口，纯本地数据包也可被发现。
pub(in crate::server) fn initialize<D: BorrowMut<Database>>(store: &mut Store<D>) -> io::Result<()> {
    let root = store.disk.games()?;
    let cache = store.disk.cache()?;
    let live = Live { root: &root, cache: &cache };
    // Store 在发放目录租约前已完成可能遗留的游戏发布。
    // 源码开发或附带资源仓库的分发可离线初始化；单独二进制由运维入口取得数据。
    let distribution = std::env::current_dir()?.join("resource/Game");
    if let Some(source) = files::optional(crate::server::filesystem::open_existing(&distribution))? {
        for folder in files::folders(&source)? {
            seed_one(&source, &live, folder)?;
        }
    }
    adopt(store)
}

/// 无游戏目录的老安装无需在普通资源查询中创建新目录。
pub(super) fn recover<D: BorrowMut<Database>>(store: &mut Store<D>) -> io::Result<()> {
    let root = store.disk.existing_games()?;
    let cache = store.disk.cache()?;
    if stage::recover(root.as_ref(), &cache)? && !matches!(store.games, Games::Restored) {
        // 崩溃也可能在文件已发布、数据库未登记之间；恢复元数据绝不执行首次安装播种。
        // 手工还原/换根则先由调用者验证整树，再走同一个登记与清理步骤。
        adopt(store)?;
        if matches!(store.games, Games::Scan) {
            store.games = Games::Current;
        }
    }
    Ok(())
}
