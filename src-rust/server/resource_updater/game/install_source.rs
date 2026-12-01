//! 安装只消费活动资源根内已登记的交付包；
//! 本机散放的配置仍可用于游戏库展示。

use super::super::{Disk, templates};
use super::{
    GameVersion, LauncherInstaller, Store, files, invalid,
    model::{self, CATALOG, ChannelLaunchers, Config, DESCRIPTOR, DataFile, FILE_LIMIT, Game, Package, ReleaseNames},
    registry,
};
use crate::server::{config::Config as UserConfig, database::Database, game_install::prefix_launcher::PrefixLauncher};
use std::{borrow::BorrowMut, fs::File, io, path::Path};

pub(crate) struct InstallRegistration {
    disk: Disk,
    folder: String,
    version: GameVersion,
    registration_revision: String,
}

impl InstallRegistration {
    pub(in crate::server) fn lock() -> io::Result<Disk> {
        Disk::current(UserConfig::for_user()?)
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
        if !model::game_id(id) {
            return Err(invalid("安装来源的游戏标识无效"));
        }
        let (folder, catalog_path, version, registration_revision) =
            registration_entry(&mut store, id)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "游戏未登记；请修复游戏资源来源"))?;
        if !model::package_folder_name(&folder) {
            return Err(invalid("已登记的游戏目录无效"));
        }
        if catalog_path != CATALOG {
            return Err(invalid("已登记的安装索引必须是 manifests/index.json，请更新游戏资源来源"));
        }
        Ok(Self { disk: store.disk, folder, version, registration_revision })
    }
}

// 开发用工作树配置，生产只用已登记路径；两者最后都由交付单验证内容。
fn registration_entry<D: BorrowMut<Database>>(store: &mut Store<D>, id: &str) -> io::Result<Option<registry::InstallEntry>> {
    if store.disk.is_worktree() {
        let entry = registry::worktree(&store.disk.games()?, registry::configuration)?
            .into_iter()
            .find(|game| game.id == id)
            .map(|game| (game.folder, game.catalog, game.version, game.revision));
        return Ok(entry);
    }
    let db = store.db.borrow_mut().read_connection().map_err(io::Error::other)?;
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
            prefix_launchers: ChannelLaunchers::new(),
            verified_registration: false,
        };
        // 名称和默认项必须与发布索引来自同一交付单，不能从松散文件补齐。
        let mut config = Config::from_bytes(&source.verified(source.proof("sources.toml")?)?)?;
        source.names = config.release_names();
        source.rules = std::mem::take(&mut config.risk_control);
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
mod tests {
    use super::super::launcher_installer::INSTALLER_SPEC;
    use super::*;
    use crate::server::resource_updater::{
        game::{adopt, worktree_versions},
        tests::{installation, reopen, seed_bundle},
    };
    use serde_json::json;
    use std::fs;

    const CONFIG: &[u8] = b"type='game'\nid='test'\ngame='Test'\nversion='1.0.2'\n[entrypoints]\ncatalog='manifests/index.json'\nicon='icon.png'\n\
        [channels.studio.prefix_launcher]\nname='Studio'\npath='Program Files/Studio/Hub.exe'\ninstaller='manifests/launchers/studio.json'\n";
    const INDEX: &[u8] = br#"{"schema":2,"type":"game-install","gameId":"test","releases":[]}"#;
    const TARGET: &str = "manifests/releases/hd.json";
    const INSTALLER: &str = "manifests/launchers/studio.json";

    fn save(dir: &Path, path: &str, body: &[u8]) -> io::Result<()> {
        let target = dir.join(path);
        let result = fs::write(&target, body);
        result.map_err(|e| io::Error::new(e.kind(), format!("写入测试资源 {}：{e}", target.display())))
    }

    // 合法的发布者 JSON 也不能伪装成授权目标。
    fn install_fixture(dir: &Path) -> io::Result<()> {
        fixture_with_targets(dir, INDEX, &[(TARGET, b"[]")])
    }

    fn fixture_with_targets(dir: &Path, index: &[u8], targets: &[(&str, &[u8])]) -> io::Result<()> {
        fs::create_dir_all(dir.join("manifests/releases"))?;
        fs::create_dir_all(dir.join("manifests/launchers"))?;
        let mut files = Vec::new();
        for (path, bytes) in [
            ("sources.toml", CONFIG),
            ("icon.png", b"\x89PNG\r\n\x1a\n".as_slice()),
            (CATALOG, index),
            (INSTALLER, INSTALLER_SPEC),
            ("manifests/publisher.json", b"[]".as_slice()),
        ]
        .into_iter()
        .chain(targets.iter().copied())
        {
            save(dir, path, bytes)?;
            files.push(json!({"path":path, "size":bytes.len(), "sha256":model::digest(bytes)}));
        }
        let descriptor = json!({"schema":1, "id":"test", "type":"game", "files":files});
        save(dir, DESCRIPTOR, &serde_json::to_vec(&descriptor)?)
    }

    #[test]
    fn worktree_versions_read_current_files_without_updating_registration() -> io::Result<()> {
        let (temp, root) = installation()?;
        let mut active = reopen(&root)?;
        install_fixture(&root.join("Game/生产"))?;
        adopt(&mut active)?;

        let checkout = temp.path().join("checkout");
        seed_bundle(&checkout)?;
        let dir = checkout.join("Game/测试");
        install_fixture(&dir)?;
        let registration = InstallRegistration::load(Disk::worktree(&checkout, None)?, &mut active.db, "test")?;
        let source = InstallSource::from_registration(registration, "test")?;
        assert_eq!(source.folder, "测试");
        assert_eq!(source.catalog()?, INDEX);
        drop(source);

        let mut store = Store::from_parts(Disk::worktree(&checkout, None)?, active.db, &checkout)?;
        let config = std::str::from_utf8(CONFIG).unwrap().replace("'1.0.2'", "3");
        save(&dir, "sources.toml", config.as_bytes())?;

        let versions = worktree_versions(&store)?;
        let observed = versions.get("测试");
        assert_eq!(observed, Some(&json!(3)));
        // 库中保持生产登记，工作树的当前内容只用在本次开发查询。
        let registered = serde_json::to_value(registry::versions(&mut store.db)?)?;
        assert_eq!(registered, json!({"生产": "1.0.2"}));

        let duplicate = checkout.join("Game/重复");
        install_fixture(&duplicate)?;
        assert_eq!(worktree_versions(&store).unwrap_err().kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(duplicate)?;
        fs::remove_file(dir.join("sources.toml"))?;
        assert_eq!(worktree_versions(&store).unwrap_err().kind(), io::ErrorKind::NotFound);
        Ok(())
    }

    #[test]
    fn references_require_both_index_and_delivery_proof() -> io::Result<()> {
        let (_temp, root) = installation()?;
        let mut store = reopen(&root)?;
        let dir = root.join("Game/安装 测试");
        install_fixture(&dir)?;
        // 登记走真实的扫描与数据库事务，而不是直接向 registry 写测试行。
        adopt(&mut store)?;
        let Store { disk, mut db, .. } = store;
        let registration = InstallRegistration::load(disk, &mut db, "test")?;
        drop(db);
        let source = InstallSource::from_registration(registration, "test")?;
        assert_eq!(source.folder, "安装 测试");
        assert_eq!(source.catalog()?, INDEX);
        let sha = model::digest(b"[]");
        assert_eq!(source.target(TARGET, &sha)?, b"[]");
        assert!(source.check_target(TARGET, &model::digest(b"{}")).is_err());
        assert!(source.check_target("manifests/publisher.json", &sha).is_err());
        assert!(source.check_target("manifests/releases/../publisher.json", &sha).is_err());
        // 手工篡改正文，即使长度没变也不能取得旧交付单的授权；检查引用不读正文。
        save(&dir, TARGET, b"{}")?;
        source.check_target(TARGET, &sha)?;
        assert!(source.target(TARGET, &sha).is_err());
        let extra = "manifests/releases/extra.json";
        save(&dir, extra, b"[]")?;
        assert!(source.check_target(extra, &sha).is_err());
        Ok(())
    }

    #[test]
    fn import_resolves_verified_targets_without_guessing_or_launching_the_installer() -> io::Result<()> {
        use crate::server::game_install::manifest::import_entry;
        let (_temp, root) = installation()?;
        let mut store = reopen(&root)?;
        let dir = root.join("Game/测试");
        let mut releases = Vec::new();
        let mut targets = Vec::new();
        for (channel, quality, entry, install) in [
            ("retail", "hd", "Client/Game.exe", json!({"kind":"files"})),
            ("retail", "sd", "Legacy/Game.exe", json!({"kind":"files"})),
            (
                "studio",
                "",
                "Launcher.exe",
                json!({
                    "kind":"installer", "setup":"setup.exe", "entrySha256":"a".repeat(64), "prefixEntry":"Program Files/Studio/Hub.exe"
                }),
            ),
            ("public", "", "Client/Binaries/Game.exe", json!({"kind":"files"})),
        ] {
            // 发布摘要绑定原始目标字节，入口解析必须经过与下载相同的交付验证。
            let selection = json!({"channel":channel, "quality":quality, "version":"1"});
            let target = json!({
                "schema":1, "type":"game-install-target", "gameId":"test", "selection":selection, "entry":entry, "assets":[], "install":install
            });
            let bytes = serde_json::to_vec(&target)?;
            let path = format!("manifests/releases/{channel}-{quality}.json");
            releases.push(json!({"selection":selection, "path":path, "sha256":model::digest(&bytes)}));
            targets.push((path, bytes));
        }
        let index = json!({"schema":2,"type":"game-install","gameId":"test","releases":releases});
        let target_bytes: Vec<_> = targets.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
        fixture_with_targets(&dir, &serde_json::to_vec(&index)?, &target_bytes)?;
        adopt(&mut store)?;
        let Store { disk, mut db, .. } = store;
        let registration = InstallRegistration::load(disk, &mut db, "test")?;
        let source = InstallSource::from_registration(registration, "test")?;
        let code = |channel, entry| {
            let error = import_entry(&source, "test", (channel, entry)).unwrap_err();
            crate::UiIssue::from_io(&error).map(|issue| issue.code)
        };
        // 自动值不能回落到别的渠道；手动路径也不能绕过官方启动器。
        assert_eq!(import_entry(&source, "test", ("public", ""))?, "Client/Binaries/Game.exe");
        assert_eq!(code("retail", ""), Some("GAME_IMPORT_ENTRY_REQUIRED"));
        // 手动值不依赖画质选择，但仍按 Windows 入口规则检查。
        assert_eq!(import_entry(&source, "test", ("retail", "Fixed/Game.EXE"))?, "Fixed/Game.EXE");
        assert_eq!(code("studio", ""), Some("GAME_IMPORT_LAUNCHER_REQUIRED"));
        assert_eq!(code("studio", "Game.exe"), Some("GAME_IMPORT_LAUNCHER_REQUIRED"));
        assert!(import_entry(&source, "test", ("", "Fixed/Game.exe")).is_err());
        assert!(import_entry(&source, "test", ("retail", "Client/../Game.exe")).is_err());
        Ok(())
    }

    #[test]
    fn prefix_launcher_installer_requires_verified_channel_member() -> io::Result<()> {
        let (_temp, root) = installation()?;
        let mut store = reopen(&root)?;
        let dir = root.join("Game/Studio");
        install_fixture(&dir)?;
        adopt(&mut store)?;
        let Store { disk, mut db, .. } = store;
        let registration = InstallRegistration::load(disk, &mut db, "test")?;
        let source = InstallSource::from_registration(registration, "test")?;
        assert!(source.prefix_launcher_installer("public").is_err());
        let installer = source.prefix_launcher_installer("studio")?;
        assert_eq!(installer.filename, "StudioInstaller.exe");
        assert_eq!(installer.size, 7);
        assert_eq!(installer.url, "https://example.test/setup?public=1");
        assert_eq!(installer.sha256, "a".repeat(64));
        let fake = String::from_utf8_lossy(INSTALLER_SPEC).replace("StudioInstaller.exe", "ForgedInstaller.exe");
        save(&dir, INSTALLER, fake.as_bytes())?;
        assert!(source.prefix_launcher_installer("studio").is_err());
        Ok(())
    }
}
