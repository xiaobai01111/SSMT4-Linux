//! 测试在临时资源根和私有 SQLite 上经过生产引导入口，不依赖用户的运行数据。

use super::{
    Access, Store, bootstrap,
    bootstrap_receipt::Pending,
    disk::Disk,
    ledger::Ledger,
    manifest::{self, INDEX, PACKAGE},
};
use crate::server::{
    cache_management::{in_test_home, test_settlement_lease},
    config::Config,
    database::Database,
    filesystem::{UserDirs, open_child, open_existing},
    resource_version::ResourceVersion::Legacy,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use tempfile::{TempDir, tempdir};

pub(super) const INDEX_FIXTURE: &str = "version = 1\nsources = []\n";
pub(super) const CHILD_FIXTURE: &str = "version = 1\nsources = []\n";
const BUNDLE: &str = "bundle";

pub(super) fn seed_bundle(root: &Path) -> io::Result<()> {
    // 全部来源为合成数据；缺失、回放、损坏均从同一套已验证的版本出发。
    for (path, bytes) in [
        (INDEX, INDEX_FIXTURE),
        ("Proton/sources.toml", CHILD_FIXTURE),
        ("Dxvk/sources.toml", CHILD_FIXTURE),
        ("Vkd3d/sources.toml", "version = 2\nsources = []\n"),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().expect("夹具清单目录"))?;
        fixture(&file, bytes)?;
    }
    Ok(())
}

pub(super) fn plan(disk: &Disk, db: &mut Database) -> io::Result<Pending> {
    let bundle = tempdir()?;
    seed_bundle(bundle.path())?;
    // 退出函数即删除分发树，后续恢复只能读取已持久化的候选。
    Ok(bootstrap::plan_initialization(disk, db, bundle.path())?.expect("夹具应可初始化"))
}

pub(super) fn open_user_fixture() -> io::Result<Store> {
    let bundle = tempdir()?;
    seed_bundle(bundle.path())?;
    let config = Config::for_user()?;
    let db = Database::open_user_at(config.directory_handle(), true).map_err(io::Error::other)?;
    Store::from_parts(Disk::current(config)?, db, bundle.path())
}

// 活动树和缓存均位于同一私有数据目录，移动其中一棵不会改变另外一棵的内容。
pub(super) fn installation() -> io::Result<(TempDir, PathBuf)> {
    let temp = tempdir()?;
    let root = temp.path().join("resource");
    fs::create_dir(&root)?;
    seed_bundle(&temp.path().join(BUNDLE))?;
    Ok((temp, root))
}

// 每个测试独占资源根，重开同一个 SQLite 文件可区分首次安装与已登记安装。
// 分发模板由各用例独立提供，不依赖开发机的工作树或现有资源。
pub(super) fn reopen(root: &Path) -> io::Result<Store> {
    let data = root.parent().expect("夹具数据目录");
    let db = Database::open_at(&data.join("state.sqlite3")).map_err(io::Error::other)?;
    let cache = open_child(&open_existing(data)?, Path::new("cache"))?;
    let records = open_child(&cache, Path::new("resource"))?;
    Store::from_parts(Disk::lock(open_existing(root)?, records)?, db, &data.join(BUNDLE))
}

fn fixture(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let written = fs::write(path, bytes);
    written.map_err(|e| io::Error::new(e.kind(), format!("写入夹具 {}：{e}", path.display())))
}

// 通过多次开关连接验证后续读取依据持久标志，而非某个进程中的初始化缓存。
fn rejection(root: &Path) -> String {
    reopen(root).err().expect("应拒绝不一致的活动清单").to_string()
}

#[test]
fn restored_tree_signals_only_after_adoption_is_durable() -> io::Result<()> {
    in_test_home("server::resource_updater::tests::restored_tree_signals_only_after_adoption_is_durable", restoration_signal)
}

fn restoration_signal() -> io::Result<()> {
    let (signals, _host) = test_settlement_lease()?;
    let signal = signals.join("resource_updater");
    // 先移除首装产生的信号，防止把它误认成恢复后的新通知。
    drop(open_user_fixture()?);
    fs::remove_file(&signal)?;
    let active = UserDirs::current()?.data_dir().join("resource");
    let saved = active.with_file_name("saved-resource");
    let moved = fs::rename(&active, &saved);
    moved?;
    // 缺失态虽已提交，却没有新的资源发布或释放，不能触发回收。
    assert!(matches!(Store::access_user()?, Access::Missing(..)));
    assert!(!signal.exists());
    fs::remove_dir(&active)?;
    let restored = fs::rename(saved, active);
    restored?;
    // 手动归还和完整下载发布共用 Store 的接管事务；ready 后才提交回收信号。
    let adopted = Store::for_user()?;
    let connection = adopted.db.read_connection().map_err(io::Error::other)?;
    assert!(matches!(super::bootstrap::phase(connection)?, super::bootstrap::Phase::Ready(_)));
    assert!(signal.is_file());
    Ok(())
}

#[test]
fn worktree_store_checks_live_manifests_without_installing_resources() -> io::Result<()> {
    let (temp, root) = installation()?;
    seed_bundle(&root)?;
    // 工作树可按各项独立编辑，混合历史整数和点分版本。
    fixture(&root.join(INDEX), "version = '1.0.0'\nsources = []\n")?;
    let path = "Proton/sources.toml";
    let revised = b"version='1.10.0'\nsources=[]\n";
    fixture(&root.join(path), revised)?;
    let open = || {
        let db = Database::open_at(&temp.path().join("state.sqlite3")).map_err(io::Error::other)?;
        Store::access_parts(Disk::worktree(&root, None)?, db, &temp.path().join(BUNDLE))
    };
    let mut access = open()?;
    assert_eq!(access.prepare_startup()?, super::StartupResources::Ready);
    let store = access.ready()?;
    assert_eq!(store.contents(path)?, revised);
    assert!(store.disk.existing_games()?.is_none());
    assert_eq!(store.disk.games().unwrap_err().kind(), io::ErrorKind::NotFound);
    assert_eq!(store.disk.replace(PACKAGE, b"").unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert!(matches!(bootstrap::phase(store.db.read_connection().map_err(io::Error::other)?)?, bootstrap::Phase::New));
    assert!(!root.join(PACKAGE).exists());
    assert!(!root.join("Game").exists());
    assert!(!temp.path().join("cache").exists());
    drop(store);

    fs::create_dir(root.join("Game"))?;
    // 预览不能把没编辑的历史值也强制转换成字符串。
    let receipt = super::preview::worktree(&open()?.ready()?)?;
    assert_eq!(receipt["package"]["resources"]["resource"], "1.0.0");
    assert_eq!(receipt["package"]["resources"]["Proton"], "1.10.0");
    assert_eq!(receipt["remote"]["Proton"], "1.10.0");
    assert_eq!(receipt["remote"]["Dxvk"], 1);
    assert_eq!(receipt["available"], false);
    assert_eq!(receipt["origin"], super::preview::WORKTREE);

    fixture(&root.join(INDEX), "version='1.0.0'\nfiles=['Proton/sources.toml']\n")?;
    fs::remove_file(root.join(path))?;
    assert!(matches!(open(), Err(error) if error.kind() == io::ErrorKind::NotFound));
    std::os::unix::fs::symlink(temp.path().join(BUNDLE).join(path), root.join(path))?;
    assert!(matches!(open(), Err(error) if error.kind() == io::ErrorKind::InvalidData));
    Ok(())
}

#[test]
fn first_install_registers_actual_versions_and_preserves_legacy_customizations() -> io::Result<()> {
    let (temp, root) = installation()?;
    let path = "Proton/sources.toml";
    // 安装器可能已随活动目录预置总索引，但没有为用户生成账本。
    fs::create_dir(root.join("resource"))?;
    fixture(&root.join(INDEX), INDEX_FIXTURE)?;
    fs::create_dir(root.join("Proton"))?;
    let custom = b"# user\nversion=10\nsources=[]\n";
    // 历史布局只初始化了 Proton，数字 10 来自它的活动文件。
    fixture(&root.join(path), custom)?;
    // 真实首次安装需要发布并登记带直接附件的分发清单。
    let (reshade, _) = reshade_fixture()?;
    let bundle = temp.path().join(BUNDLE);
    fs::create_dir(bundle.join("3DMigoto"))?;
    fixture(&bundle.join(MIGOTO_PATH), &reshade)?;
    let store = reopen(&root)?;
    assert_eq!(store.ledger.version(path)?, Some(Legacy(10)));
    assert_eq!(store.contents(path)?, custom);
    assert_eq!(store.ledger.version(INDEX)?, Some(Legacy(1)));
    // 旧版本只初始化过 Proton 时，其余条目来自经验证的分发模板。
    assert_eq!(store.ledger.version("Dxvk/sources.toml")?, Some(Legacy(1)));
    assert_eq!(store.ledger.version("Vkd3d/sources.toml")?, Some(Legacy(2)));
    assert_eq!(store.ledger.version(MIGOTO_PATH)?, Some(Legacy(17)));
    assert_eq!(store.contents(MIGOTO_PATH)?, reshade.as_bytes());
    drop(store);
    // 建账后即使移走分发树，业务也只信任活动树与持久账本。
    fs::remove_dir_all(bundle)?;
    let package = fs::read(root.join(PACKAGE))?;
    // 持久账本和初始化后第二次打开的运行时视图必须完全一致。
    let reopened = reopen(&root)?;
    assert_eq!(reopened.ledger, Ledger::from_bytes(&package)?);
    assert_eq!(reopened.contents(MIGOTO_PATH)?, reshade.as_bytes());
    Ok(())
}

const MIGOTO_PATH: &str = "3DMigoto/sources.toml";

fn reshade_fixture() -> io::Result<(String, toml::Value)> {
    // 使用随程序独立分发的官方授权，不依赖当前资源工作树。
    let policy: toml::Table = crate::distribution::bundled_sources("3dmigoto-releases-v1.toml")?;
    let rows = policy["sources"].as_array().expect("随包提供来源表");
    let source = rows.iter().find(|row| row["id"].as_str() == Some("reshade-addon")).expect("随包提供 ReShade 固定来源");
    let table = toml::Table::from_iter([("sources".into(), toml::Value::Array(vec![source.clone()]))]);
    let body = toml::to_string(&table).map_err(io::Error::other)?;
    Ok((format!("version = 17\n{body}"), source["pinned"].clone()))
}

#[test]
fn direct_provider_requires_exact_reshade_pins_and_keeps_repository_validation() -> io::Result<()> {
    let (published, pin) = reshade_fixture()?;
    let direct = &pin["direct"];
    let altered = [
        (&direct["url"], "https://foreign.example/other.exe".to_owned()),
        (&pin["sha256"], "ab".repeat(32)),
        (&direct["runtime_sha256"], "cd".repeat(32)),
    ];
    // 摘要仍格式正确，拒绝原因必须是内容不符合固定授权。
    for (trusted, replacement) in altered {
        let damaged = published.replacen(trusted.as_str().expect("固定字段为字符串"), &replacement, 1);
        let local = manifest::validate_local(MIGOTO_PATH, damaged.as_bytes()).unwrap_err();
        let remote = manifest::validate_remote(MIGOTO_PATH, damaged.as_bytes()).unwrap_err();
        assert!(local.to_string().contains("固定的官方完整附加组件安装器"));
        assert!(remote.to_string().contains("固定的官方完整附加组件安装器"));
    }
    let generic = manifest::validate_remote("Proton/sources.toml", published.as_bytes()).unwrap_err();
    assert!(generic.to_string().contains("来源提供方无效"));
    // 专用校验接受仓库名称中的点，但待发布的仓库仍须符合通用协议。
    let mixed = format!(
        "{published}\n[[sources]]\nid = 'ordinary'\nname = 'Example'\nrepo = 'example.org/project'\nprovider = 'github_releases'\n"
    );
    let rejected = manifest::validate_remote(MIGOTO_PATH, mixed.as_bytes()).unwrap_err();
    assert!(rejected.to_string().contains("仓库名无效"));
    let late_version = format!("# 分发清单\n\n\n{published}");
    let rejected = manifest::validate_remote(MIGOTO_PATH, late_version.as_bytes()).unwrap_err();
    assert!(rejected.to_string().contains("清单前三行缺少顶层 version"));
    Ok(())
}

#[test]
fn missing_damaged_and_incomplete_ledgers_are_distinct_and_preserved() -> io::Result<()> {
    let (_temp, root) = installation()?;
    drop(reopen(&root)?);
    let path = root.join(PACKAGE);
    fs::remove_file(&path)?;
    assert!(rejection(&root).contains("缺失"));
    // 同一已登记安装不能因为执行一次失败的检查就变回首次安装。
    assert!(!path.exists());
    let incomplete = "schema_version=1\n[resources]\nresource=1";
    for (contents, error) in [("broken [", "损坏"), (incomplete, "缺少")] {
        fixture(&path, contents)?;
        assert!(rejection(&root).contains(error));
        assert_eq!(fs::read_to_string(&path)?, contents);
    }
    Ok(())
}

#[test]
fn never_overwrites_an_unrecognized_preledger_index() -> io::Result<()> {
    let (_new, fresh) = installation()?;
    fs::create_dir(fresh.join("resource"))?;
    // 无引导记录的较高总索引不能被发行模板的初始版本覆盖。
    let index = "version=9\nfiles=[]";
    fixture(&fresh.join(INDEX), index)?;
    assert!(rejection(&fresh).contains("未知来源"));
    assert_eq!(fs::read_to_string(fresh.join(INDEX))?, index);
    assert!(!fresh.join(PACKAGE).exists());
    Ok(())
}

#[test]
fn reports_both_conflicting_versions_without_rewriting_the_ledger() -> io::Result<()> {
    let (_old, installed) = installation()?;
    drop(reopen(&installed)?);
    let ledger = fs::read(installed.join(PACKAGE))?;
    fixture(&installed.join("Proton/sources.toml"), "version=3\nsources=[]")?;
    // 明确指出两侧版本，把用户直接修改的文件与账本原样留给维护者。
    let message = rejection(&installed);
    assert!(message.contains("Proton") && message.contains("为 1") && message.contains("为 3"));
    let after = fs::read(installed.join(PACKAGE))?;
    assert_eq!(after, ledger);
    Ok(())
}

#[test]
fn index_and_ledger_keys_confine_paths_to_source_manifests() -> io::Result<()> {
    // 程序更新和本地账本均不能借助子清单登记进入 Git 读取流程。
    for path in [PACKAGE, INDEX, "SSMT4-Linux/sources.toml", "../Dxvk/sources.toml", "/A/sources.toml", "a/b/sources.toml"] {
        assert!(manifest::child_id(path).is_err());
    }
    assert_eq!(manifest::child_id("Future-2/sources.toml")?, "Future-2");
    // 引号中的转义键仍是顶层 version，而多行字符串中的同名文本不是另一个赋值。
    let quoted = br#""\u0076ersion"=10
note="""
version=2
""""#;
    assert_eq!(manifest::header_version(quoted)?, Legacy(10));
    // 登记按文件而非来源数量计数，重复路径即使字符串完全相同也要报错。
    assert!(manifest::Index::from_bytes(b"version=1\nfiles=['A/sources.toml','A/sources.toml']").is_err());
    assert!(Ledger::from_bytes(b"schema_version=1\n[resources]\nresource=1\n'../other'=4").is_err());
    Ok(())
}

// 用真实初始化产生的候选字节构造崩溃窗口，而非靠模板猜测本机账本。
struct Interrupted {
    root: PathBuf,
    cache: PathBuf,
    index: Vec<u8>,
    package: Vec<u8>,
    data: TempDir,
}

impl Interrupted {
    fn capture() -> io::Result<Self> {
        let (data, root) = installation()?;
        let mut store = reopen(&root)?;
        let cache = data.path().join("cache/resource");
        let index = store.contents(INDEX)?;
        let package = store.ledger.to_bytes()?;
        fixture(&cache.join("bootstrap-index.toml"), &index)?;
        fixture(&cache.join("bootstrap-package.toml"), &package)?;
        // 只回拨持久阶段，不删活动子清单，以模拟两个文件发布之间的中断。
        let conn = store.db.connection().map_err(io::Error::other)?;
        let changed = conn.execute("UPDATE resource_ledger SET phase='initializing'", []);
        assert_eq!(changed.map_err(io::Error::other)?, 1);
        // 离开作用域释放数据库与资源锁；
        // 重开的 Store 只能依据磁盘中的证据。
        Ok(Self { root, cache, index, package, data })
    }

    // 保持原资源目录及候选 inode 不变，
    // 只破坏缓存区内的名字；外部目标不属于恢复协议。
    fn detach_candidate(&self) -> io::Result<(PathBuf, PathBuf)> {
        let outside = self.data.path().join("outside");
        let candidate = self.cache.join("bootstrap-package.toml");
        let moved = fs::rename(&candidate, &outside);
        moved.map_err(|e| io::Error::new(e.kind(), format!("移走账本候选：{e}")))?;
        Ok((candidate, outside))
    }

    // 重开失败不只要保留活动索引，也不得通过恶意链接改写原本正确的候选。
    fn assert_preserved(&self, outside: &Path) -> io::Result<()> {
        let preserved_candidate = fs::read(outside)?;
        let visible_index = fs::read(self.root.join(INDEX))?;
        assert_eq!(preserved_candidate, self.package);
        assert_eq!(visible_index, self.index);
        assert!(!self.root.join(PACKAGE).exists());
        Ok(())
    }
}

#[test]
fn resumes_initialization_after_index_or_package_publication() -> io::Result<()> {
    for package_visible in [false, true] {
        let Interrupted { root, cache, index, package, data: _data } = Interrupted::capture()?;
        if !package_visible {
            fs::remove_file(root.join(PACKAGE))?;
        }
        // 无论中断时是否已发布账本，下一次打开都要恢复同一份候选原文。
        let resumed = reopen(&root)?;
        assert_eq!(resumed.ledger.to_bytes()?, package);
        assert_eq!(resumed.disk.read_bytes(PACKAGE)?, Some(package));
        assert_eq!(resumed.contents(INDEX)?, index);
        // 成功续作后候选不得继续占用缓存，下一次启动以活动账本为准。
        assert!(!cache.join("bootstrap-index.toml").exists());
        assert!(!cache.join("bootstrap-package.toml").exists());
    }
    Ok(())
}

#[test]
fn incomplete_or_redirected_bootstrap_candidates_never_reseed() -> io::Result<()> {
    let evidence = Interrupted::capture()?;
    let (candidate, outside) = evidence.detach_candidate()?;
    fs::remove_file(evidence.root.join(PACKAGE))?;
    // 不得仅凭一份候选或目录外的链接恢复，也不能退回首装路径生成新账本。
    assert!(rejection(&evidence.root).contains("缺少"));
    std::os::unix::fs::symlink(&outside, candidate)?;
    assert!(reopen(&evidence.root).is_err());
    evidence.assert_preserved(&outside)
}
