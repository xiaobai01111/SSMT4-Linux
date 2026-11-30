//! 安装只消费活动资源根内已登记的交付包；
//! 本机散放的配置仍可用于游戏库展示。

use super::super::{Disk, templates};
use super::{
    GameVersion, Store, files, invalid,
    model::{self, CATALOG, Config, DESCRIPTOR, DataFile, FILE_LIMIT, Game, Package, ReleaseNames},
    registry,
};
use crate::server::{config::Config as UserConfig, database::Database};
use std::{borrow::BorrowMut, fs::File, io, path::Path};

pub(crate) struct InstallRegistration {
    disk: Disk,
    folder: String,
    version: GameVersion,
}

impl InstallRegistration {
    pub(in crate::server) fn lock() -> io::Result<Disk> {
        Disk::current(UserConfig::for_user()?)
    }

    /// 先固定活动资源根，再借用任务数据库，避免锁顺序反转。
    /// 登记只核对目录、索引入口和配置版本，不加载交付包。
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
        let (folder, catalog_path, version) =
            registration_entry(&mut store, id)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "游戏未登记；请修复游戏资源来源"))?;
        if !model::package_folder_name(&folder) {
            return Err(invalid("已登记的游戏目录无效"));
        }
        if catalog_path != CATALOG {
            return Err(invalid("已登记的安装索引必须是 manifests/index.json，请更新游戏资源来源"));
        }
        Ok(Self { disk: store.disk, folder, version })
    }
}

// 开发用工作树配置，生产只用已登记路径；两者最后都由交付单验证内容。
fn registration_entry<D: BorrowMut<Database>>(store: &mut Store<D>, id: &str) -> io::Result<Option<(String, String, GameVersion)>> {
    if store.disk.is_worktree() {
        let entry = registry::worktree(&store.disk.games()?, registry::configuration)?
            .into_iter()
            .find(|game| game.id == id)
            .map(|game| (game.folder, game.catalog, game.version));
        return Ok(entry);
    }
    let db = store.db.borrow_mut().read_connection().map_err(io::Error::other)?;
    registry::install_entry(db, id)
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
    pub(crate) rules: crate::server::game_install::rules::Rules,
}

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
        let InstallRegistration { disk, folder, version } = registration;
        let dir = files::directory(&disk.games()?, &folder)?;
        // 描述符覆盖所有被引用的文件；
        // 仅使用展示用 revision 会漏掉目标表变化。
        let descriptor = files::read_data(&dir, DESCRIPTOR, FILE_LIMIT)
            .map_err(|e| io::Error::new(e.kind(), format!("无法读取安装交付单，请修复游戏资源来源：{e}")))?;
        let package = Package::from_bytes(&descriptor)?;
        if package.id != id {
            return Err(invalid("安装交付单与登记游戏不符"));
        }
        // 同一交付包换了登记目录也需要重新选择，避免冻结后目标游戏路径漂移。
        let stamp = model::digest(&descriptor);
        let revision = model::digest(format!("{folder}\0{stamp}").as_bytes());
        let mut proofs = package.files;
        proofs.sort_unstable_by(|a, b| a.path.cmp(&b.path));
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
        };
        // 名称和默认项必须与发布索引来自同一交付单，不能从松散文件补齐。
        let mut config = Config::from_bytes(&source.verified(source.proof("sources.toml")?)?)?;
        source.names = config.release_names();
        source.rules = std::mem::take(&mut config.risk_control);
        let config = Game::from_config(&source.folder, config)?;
        if config.id != id || config.version != version {
            return Err(invalid("安装来源配置与游戏登记不符，请修复来源"));
        }
        // 默认选择只从已校验的配置取值，不相信数据库中的可重建展示缓存。
        source.default_channel = config.default_channel;
        source.default_quality = config.default_quality;
        Ok(source)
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
    use super::*;
    use crate::server::resource_updater::{
        game::{adopt, worktree_versions},
        tests::{installation, reopen, seed_bundle},
    };
    use serde_json::json;
    use std::fs;

    const CONFIG: &[u8] =
        b"type='game'\nid='test'\ngame='Test'\nversion='1.0.2'\n[entrypoints]\ncatalog='manifests/index.json'\nicon='icon.png'\n";
    const INDEX: &[u8] = br#"{"schema":2,"type":"game-install","gameId":"test","releases":[]}"#;
    const TARGET: &str = "manifests/releases/hd.json";

    fn save(dir: &Path, path: &str, body: &[u8]) -> io::Result<()> {
        let target = dir.join(path);
        let result = fs::write(&target, body);
        result.map_err(|e| io::Error::new(e.kind(), format!("写入测试资源 {}：{e}", target.display())))
    }

    // 合法的发布者 JSON 也不能伪装成授权目标。
    fn install_fixture(dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir.join("manifests/releases"))?;
        let mut files = Vec::new();
        for (path, bytes) in [
            ("sources.toml", CONFIG),
            ("icon.png", b"\x89PNG\r\n\x1a\n".as_slice()),
            (CATALOG, INDEX),
            (TARGET, b"[]".as_slice()),
            ("manifests/publisher.json", b"[]".as_slice()),
        ] {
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
}
