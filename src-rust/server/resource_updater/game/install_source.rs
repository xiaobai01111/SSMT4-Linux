//! 安装只消费活动资源根内已登记的交付包；
//! 本机散放的配置仍可用于游戏库展示。

use super::super::{Disk, templates};
use super::{
    GameVersion, LauncherInstaller, Store, files, invalid,
    model::{self, CATALOG, ChannelLaunchers, Config, DESCRIPTOR, DataFile, FILE_LIMIT, Game, Package, ReleaseNames},
    registry,
};
use crate::server::{
    config::Config as UserConfig, database::Database, filesystem::UserDirs, game_install::prefix_launcher::PrefixLauncher,
};
use rusqlite::Connection;
use std::{borrow::BorrowMut, fs::File, io, path::Path};

pub(crate) struct InstallRegistration {
    disk: Disk,
    folder: String,
    version: GameVersion,
    registration_revision: String,
}

impl InstallRegistration {
    pub(in crate::server) fn lock() -> io::Result<Disk> {
        let data = if crate::development_resources().is_some() { None } else { Some(UserDirs::current()?.open_data_dir()?) };
        Disk::open_current_in(UserConfig::for_user()?, true, data)
    }

    /// 先固定活动资源根，再借用任务数据库，避免锁顺序反转。
    /// 登记只读取信任记录，不加载交付包。
    /// 释放任务状态锁后再用 `InstallSource::from_registration` 校验交付包。
    /// 冷启动时沿用同一外部资源根；已有活动账本优先。
    pub(in crate::server) fn load(disk: Disk, db: &mut Database, id: &str) -> io::Result<Self> {
        let store = Store::access_parts(disk, db, Path::new(templates::BUNDLE))?.ready()?;
        Self::from_store(store, id)
    }

    fn from_store<D: BorrowMut<Database>>(mut store: Store<D>, id: &str) -> io::Result<Self> {
        let db = store.db.borrow_mut().read_connection().map_err(io::Error::other)?;
        Self::from_disk(store.disk, db, id)
    }

    fn from_disk(disk: Disk, db: &Connection, id: &str) -> io::Result<Self> {
        if !model::game_id(id) {
            return Err(invalid("安装来源的游戏标识无效"));
        }
        let (folder, catalog_path, version, registration_revision) =
            registration_entry(&disk, db, id)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "游戏未登记；请修复游戏资源来源"))?;
        if !model::package_folder_name(&folder) {
            return Err(invalid("已登记的游戏目录无效"));
        }
        if catalog_path != CATALOG {
            return Err(invalid("已登记的安装索引必须是 manifests/index.json，请更新游戏资源来源"));
        }
        Ok(Self { disk, folder, version, registration_revision })
    }
}

// 开发用工作树配置，生产只用已登记路径；两者最后都由交付单验证内容。
fn registration_entry(disk: &Disk, db: &Connection, id: &str) -> io::Result<Option<registry::InstallEntry>> {
    if disk.is_worktree() {
        let entry = registry::worktree(&disk.games()?, registry::configuration)?
            .into_iter()
            .find(|game| game.id == id)
            .map(|game| (game.folder, game.catalog, game.version, game.revision));
        return Ok(entry);
    }
    registry::install_entry(db, id)
}

// 固定清单的真实字节，配置和索引随后只接受这一份清单中的成员。
fn delivery(dir: &File, (id, registered): (&str, Option<&str>)) -> io::Result<(String, Vec<DataFile>)> {
    let descriptor = files::read_data(dir, DESCRIPTOR, FILE_LIMIT)
        .map_err(|e| io::Error::new(e.kind(), format!("无法读取安装交付单，请修复游戏资源来源：{e}")))?;
    let stamp = model::digest(&descriptor);
    if registered.is_some_and(|expected| expected != stamp) {
        return Err(invalid("安装交付单 SHA-256 与游戏登记不一致，请修复资源来源"));
    }
    let mut package = Package::from_bytes(&descriptor)?;
    if package.id != id {
        return Err(invalid("安装交付单与登记游戏不符"));
    }
    package.files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok((stamp, package.files))
}

// 安装来源持有整轮资源租约，所以冻结计划不会混用两个版本的包。
pub(crate) struct InstallSource {
    // 只保留资源目录租约，不让数据库或宿主状态锁跟着交付包的磁盘读取走。
    _disk: Disk,
    dir: File,
    // 按路径排序后可直接以借用的字符串查找，不复制交付单的路径或摘要。
    proofs: Vec<DataFile>,
    pub(crate) folder: String,
    pub(crate) revision: String,
    pub(crate) default_channel: String,
    pub(crate) default_quality: String,
    pub(crate) names: ReleaseNames,
    recovery_files: Vec<super::RecoveryFile>,
    prefix_launchers: ChannelLaunchers,
    // 只有已绑定本次交付单或可重建登记修订的来源才能撤销旧要求。
    verified_registration: bool,
    pub(crate) rules: crate::server::game_install::rules::Rules,
}

// 读取期间保持目录句柄和登记绑定；对外只返回交付单授权的数据。
impl InstallSource {
    /// 转移展示字段并释放资源锁，后续的任务 I/O 不再占用来源租约。
    pub(crate) fn into_identity(self) -> (String, String) {
        (self.folder, self.revision)
    }

    /// 使用本次会话的资源根，不触发首次播种。
    pub(crate) fn for_game(id: &str) -> io::Result<Self> {
        Self::from_registration(InstallRegistration::from_store(Store::for_user()?, id)?, id)
    }

    /// 预检与启动核对同一份发行配置，但不借助会修复资源的写入路径。
    pub(crate) fn for_check(db: &Connection, id: &str) -> io::Result<Self> {
        let disk = Disk::observe(&UserDirs::current()?.data_dir())?;
        Self::from_registration(InstallRegistration::from_disk(disk, db, id)?, id)
    }

    /// 只从仍登记的交付资源取得授权；无声明的资源不用重新读取交付单。
    pub(crate) fn for_recovery(data: &Path, db: &Connection, id: &str) -> io::Result<Option<Self>> {
        let Some((folder, catalog, version, registration_revision)) = registry::install_entry(db, id)? else { return Ok(None) };
        if !model::game_id(id) || !model::package_folder_name(&folder) || catalog != CATALOG {
            return Err(invalid("游戏设置声明的资源登记无效"));
        }
        let disk = Disk::try_observe(data)?;
        let dir = files::directory(&disk.games()?, &folder)?;
        let config = Config::from_bytes(&files::read_data(&dir, "sources.toml", 1024 * 1024)?)?;
        if config.recovery_files.is_empty() {
            return Ok(None);
        }
        let source = Self::from_registration(InstallRegistration { disk, folder, version, registration_revision }, id)?;
        if !source.verified_registration {
            return Err(invalid("游戏设置声明与已校验的资源登记不符"));
        }
        Ok(Some(source))
    }

    pub(crate) fn recovery_files(&self) -> &[super::RecoveryFile] {
        &self.recovery_files
    }

    pub(crate) fn from_registration(registration: InstallRegistration, id: &str) -> io::Result<Self> {
        // 生产资源可来自正式同步或主动注册，不能由同目录散放文件改写。
        let InstallRegistration { disk, folder, version, registration_revision } = registration;
        let package_sha256 = registration_revision.split_once(':').map(|(_, stamp)| stamp);
        let worktree = disk.is_worktree();
        let dir = files::directory(&disk.games()?, &folder)?;
        let (stamp, proofs) = delivery(&dir, (id, package_sha256))?;
        // 同一交付包换了登记目录也需要重新选择，避免冻结后目标游戏路径漂移。
        let revision = model::digest(format!("{folder}\0{stamp}").as_bytes());
        let mut source = Self {
            _disk: disk,
            dir,
            proofs,
            revision,
            folder,
            default_channel: String::new(),
            default_quality: String::new(),
            names: ReleaseNames::default(),
            rules: Default::default(),
            recovery_files: Vec::new(),
            prefix_launchers: ChannelLaunchers::new(),
            verified_registration: false,
        };
        // 名称和默认项必须与发布索引来自同一交付单，不能从松散文件补齐。
        let mut config = Config::from_bytes(&source.verified(source.proof("sources.toml")?)?)?;
        source.names = config.release_names();
        source.rules = std::mem::take(&mut config.risk_control);
        source.recovery_files = std::mem::take(&mut config.recovery_files);
        source.prefix_launchers = config.take_prefix_launchers();
        if package_sha256.is_none() && !worktree && source.prefix_launchers.values().any(Option::is_some) {
            return Err(invalid("前缀启动器的安装交付单尚未核验登记，请更新游戏资源来源"));
        }
        let config = Game::from_config(&source.folder, config)?;
        // 核对来源自身身份，避免把一个已发布游戏的启动策略交给另一安装。
        if config.id != id || config.version != version {
            return Err(invalid("安装来源配置与游戏登记不符，请修复来源"));
        }
        source.verified_registration =
            worktree || package_sha256.is_some() || source.matches_registered_revision(&config, &registration_revision);
        // 默认选择只从已校验的配置取值，不相信数据库中的可重建展示缓存。
        source.default_channel = config.default_channel;
        source.default_quality = config.default_quality;
        Ok(source)
    }

    /// 外层 None 表示渠道或来源无权修改登记，内层 None 是经核验的明确撤销。
    pub(crate) fn prefix_launcher(&self, channel: &str) -> Option<Option<&PrefixLauncher>> {
        let launcher = self.prefix_launchers.get(channel)?.as_ref().map(|(launcher, _)| launcher);
        (launcher.is_some() || self.verified_registration).then_some(launcher)
    }

    /// 只用同一已核验配置里的渠道键，不把本地展示配置当作导入授权。
    pub(crate) fn import_channels(&self) -> impl Iterator<Item = &str> {
        self.prefix_launchers
            .keys()
            .map(String::as_str)
            .filter(|key| self.verified_registration && crate::server::game_install::manifest::valid_choice(key))
    }

    fn matches_registered_revision(&self, config: &Game, registered: &str) -> bool {
        // 仅使用交付单内的摘要重建展示修订；不重复散列图像、索引或目标正文。
        let mut hashes = String::with_capacity(4 * 64 + 3);
        for path in std::iter::once("sources.toml").chain(config.entries()) {
            let Ok(proof) = self.proof(path) else {
                return false;
            };
            if !hashes.is_empty() {
                hashes.push('\n');
            }
            hashes.push_str(&proof.sha256);
        }
        model::digest(hashes.as_bytes()) == registered
    }

    /// 下载只核验所选渠道的这个成员；路径查询不读取安装器清单。
    pub(crate) fn prefix_launcher_installer(&self, channel: &str) -> io::Result<LauncherInstaller> {
        let launcher = self.prefix_launchers.get(channel).and_then(Option::as_ref);
        let (_, path) = launcher.ok_or_else(|| invalid("已安装渠道未声明前缀启动器安装包"))?;
        let proof = self.proof(path)?;
        if proof.size > 16 * 1024 {
            return Err(invalid("前缀启动器安装清单超过读取限制"));
        }
        LauncherInstaller::from_bytes(&self.verified(proof)?)
    }

    fn proof(&self, path: &str) -> io::Result<&DataFile> {
        self.proofs
            .binary_search_by(|item| item.path.as_str().cmp(path))
            .map(|i| &self.proofs[i])
            .map_err(|_| invalid(format!("安装元数据未列在同一交付单中：{path}")))
    }

    fn verified(&self, item: &DataFile) -> io::Result<Vec<u8>> {
        // 多读至多一个字节即可发现实际长度不符，不为损坏文件支付无界内存。
        let bytes = files::read_data(&self.dir, &item.path, item.size)?;
        if !item.matches(&bytes) {
            return Err(invalid(format!("安装元数据长度或 SHA-256 不符：{}", item.path)));
        }
        Ok(bytes)
    }

    pub(crate) fn catalog(&self) -> io::Result<Vec<u8>> {
        self.verified(self.proof(CATALOG)?)
    }

    fn target_proof(&self, path: &str, sha256: &str) -> io::Result<&DataFile> {
        // 只有包根相对的发布目标可进入安装协议；
        // 发布者原始快照不具有执行权限。
        if !model::release_path(path) {
            return Err(invalid("安装目标必须是 manifests/releases/ 下的 JSON 文件"));
        }
        let item = self.proof(path)?;
        if item.sha256 != sha256 {
            return Err(invalid(format!("安装索引和交付单的摘要不一致：{path}")));
        }
        Ok(item)
    }

    // 检查目标是否已声明，不会从同名活动文件推导新的授权。
    /// 库页核对引用与交付单，不读取目标表正文。
    pub(crate) fn check_target(&self, path: &str, sha256: &str) -> io::Result<()> {
        self.target_proof(path, sha256).map(|_| ())
    }

    pub(crate) fn target(&self, path: &str, sha256: &str) -> io::Result<Vec<u8>> {
        self.verified(self.target_proof(path, sha256)?)
    }

    /// 厂商索引只能来自所选发布项同一份交付单，不会从活动目录中的散放文件补齐。
    pub(crate) fn sophon(&self, path: &str) -> io::Result<Vec<u8>> {
        if !model::sophon_path(path) {
            return Err(invalid("Sophon 索引不在交付目录中"));
        }
        self.verified(self.proof(path)?)
    }
}

#[cfg(test)]
mod tests;
