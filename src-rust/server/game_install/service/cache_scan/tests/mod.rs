//! 用独立临时目录和真实数据库验证候选归属。
//! 测试只读 PE 头和内容，不执行第三方代码。

mod receipts;

use super::*;
use crate::server::{
    cache_management::{Release as CacheRelease, in_test_home},
    config::DATABASE_FILE,
    database::Database,
    download::DownloadManager,
    filesystem::{UserDirs, descriptor},
    game_install::{
        installer, layout,
        manifest::{ArchiveFormat, Asset, Choice, Hash, Install},
        registry::Receipt,
        service::Service,
    },
};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{fs, io::Seek};

const ID: i64 = 81;
const INDEX_DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
// 同一份安装和历史一起作为只读查询的依据，
// 不给缓存扫描器一条伪造的状态返回值。
const HISTORY: &str =
    "INSERT INTO install_history(job_id,kind,release_id,display_name,phase,total_bytes) VALUES(?1,'game',?2,?3,'complete',4)";
const INSTALL: &str = "INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256,integrity_sha256)
    VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)";

struct Wizard {
    task: File,
    games: File,
    final_root: File,
    media: File,
    unpacked: File,
}

impl Wizard {
    fn new(data: &File) -> io::Result<Self> {
        // 游戏安装对象和归档缓存在同一临时卷，
        // 但由两棵独立的真实目录绑定。
        let id = ID.to_string();
        let cache = task_cache::child(data, "cache".as_ref())?;
        let task = task_cache::child(&cache, id.as_ref())?;
        let games = task_cache::child(data, "Game".as_ref())?;
        let final_root = task_cache::child(&games, id.as_ref())?;
        let media = task_cache::child(&task, MEDIA.as_ref())?;
        let unpacked = task_cache::child(&task, "installer-media".as_ref())?;
        Ok(Self { task, games, final_root, media, unpacked })
    }

    fn settled(data: &File) -> io::Result<(Self, Plan, String)> {
        // 新旧回收路径共用同一份已结算安装，不以测试专用状态绕过确权。
        let wizard = Self::new(data)?;
        let plan = plan();
        let sha = plan.save(&wizard.task)?;
        wizard.seed_evidence((&plan, &sha))?;
        wizard.journals((&plan, &sha))?;
        Ok((wizard, plan, sha))
    }

    fn seed_evidence(&self, (plan, sha): (&Plan, &str)) -> io::Result<()> {
        // 仅复制项目用于 PE 验证的最小样本，
        // 夹具不会执行它。
        let image = descriptor(&self.unpacked).join("setup.exe");
        let mut from = installer::cache_test_image()?;
        from.rewind()?;
        let mut to = File::create(image)?;
        io::copy(&mut from, &mut to)?;
        let prefix = task_cache::child(&self.final_root, layout::PREFIX.as_ref())?;
        let game = task_cache::child(&self.final_root, plan.folder.as_ref())?;
        // 用正式向导准备入口建立摘要、根身份和独立执行锁。
        let roots =
            [object_identity(&self.unpacked)?, object_identity(&self.final_root)?, object_identity(&prefix)?, object_identity(&game)?];
        installer::prepare_at(&self.task, (sha, plan), ((&self.unpacked, &self.final_root), roots))
    }

    fn journals(&self, (plan, sha): (&Plan, &str)) -> io::Result<()> {
        // 父日志保留范围和已结算标识；
        // 业务日志不能由数字目录名代替。
        let record = Record {
            id: ID,
            game_id: plan.game_id.clone(),
            folder: plan.folder.clone(),
            revision: plan.revision.clone(),
            selection: Choice { channel: plan.channel.clone(), quality: plan.quality.clone(), version: plan.version.clone() },
            phase: "complete".into(),
            directory: object_identity(&self.task)?,
            plan_sha256: Some(sha.into()),
            first_transfer: Some(ID + 1),
            transfer_count: 1,
            snowflake_transfers: false,
            total: Some(plan.total_size),
            received: plan.total_size,
            attempt: Some("aa".repeat(16)),
            error: None,
            settled: true,
        };
        task_cache::save(&self.task, "game.json".as_ref(), &record)?;
        // 模拟结算后的目录位置，
        // 以真实的落盘收据和固定目录描述符生成部署记录。
        task_cache::save(&self.final_root, layout::RECEIPT.as_ref(), &Receipt::from_plan(ID, plan, sha))?;
        let receipt = task_cache::open_record(&self.final_root, layout::RECEIPT.as_ref())?.ok_or_else(invalid)?;
        task_cache::save(&self.task, "deploy.json".as_ref(), &self.deployment((plan, sha), &receipt)?)
    }

    fn deployment(&self, (plan, sha): (&Plan, &str), receipt: &File) -> io::Result<Value> {
        let prefix = task_cache::local_child(&self.final_root, layout::PREFIX.as_ref())?;
        let game = task_cache::local_child(&self.final_root, plan.folder.as_ref())?;
        let receipt = json!({"initial":".game-receipt-0123456789abcdef", "file":object_identity(receipt)?});
        // 保留最后的命名状态。
        // 扫描不得为了计量去执行构建时的原子改名。
        Ok(json!({
            "id":ID, "sha":sha, "task":object_identity(&self.task)?, "games":object_identity(&self.games)?,
            "candidate":{"initial":".game-stage-0123456789abcdef", "inode":object_identity(&self.final_root)?},
            "prefix":object_identity(&prefix)?, "game":object_identity(&game)?, "media":object_identity(&self.media)?,
            "unpacked":{"initial":".game-stage-1123456789abcdef", "inode":object_identity(&self.unpacked)?},
            "receipt":receipt, "needs_index":true, "integrity":{"staged":receipt, "digest":INDEX_DIGEST, "product":null},
            "step":"installer_ready", "seal":null,
        }))
    }
}

fn plan() -> Plan {
    // 归档来源和展开的 setup 路径保持独立，
    // 和真实归档向导的冻结格式相同。
    Plan {
        game_id: "fixture".into(),
        folder: "GameFixture".into(),
        revision: "ab".repeat(32),
        required_launcher: None,
        prefix_launcher: None,
        channel: "cn".into(),
        quality: "hd".into(),
        version: "1".into(),
        entry: "game.exe".into(),
        assets: vec![Asset {
            path: "archive.zip".into(),
            urls: vec!["https://example.test/archive.zip".into()],
            size: 4,
            hash: Hash::Sha256("bc".repeat(32)),
        }],
        total_size: 4,
        target_sha256: "ef".repeat(32),
        install: Install::Archive {
            format: ArchiveFormat::Zip,
            parts: vec!["archive.zip".into()],
            root: ".".into(),
            unpacked_bytes: 512,
            setup: Some("setup.exe".into()),
            entry_sha256: Some("cd".repeat(32)),
        },
    }
}

fn register(path: &Path, (plan, sha): (&Plan, &str)) -> io::Result<Database> {
    let database = Database::open_at(path).map_err(io::Error::other)?;
    let db = database.read_connection().map_err(io::Error::other)?;
    let history = db.execute(HISTORY, params![ID, plan.game_id, plan.folder]);
    assert_eq!(history.map_err(io::Error::other)?, 1);
    let values = params![plan.game_id, ID, plan.folder, plan.channel, plan.quality, plan.version, plan.entry, sha, INDEX_DIGEST];
    let registered = db.execute(INSTALL, values).map_err(io::Error::other)?;
    assert_eq!(registered, 1);
    Ok(database)
}

fn reader(path: &Path) -> io::Result<Connection> {
    // 模拟 Inventory 借来的连接，意外写入或迁移会立即失败。
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(io::Error::other)
}

fn scan(cache: &Path, config: &Path) -> io::Result<Inventory> {
    // 每次重新盘点都借只读连接，不能把上轮认领结果带入本轮。
    let mut out = Inventory::with_database(reader(config)?);
    cache_scan(cache, ID, &mut out)?;
    Ok(out)
}

#[test]
fn settled_unpacked_setup_is_released_without_claiming_unknown_neighbor() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let root = File::open(data.path())?;
    let (wizard, plan, sha) = Wizard::settled(&root)?;
    // 先生成有效向导凭据，再放入内容未知的相邻文件，
    // 检查释放单位是否真的逐项绑定。
    let unknown = descriptor(&wizard.unpacked).join("notes.txt");
    let write_note = fs::write(&unknown, b"keep");
    write_note?;
    let config = data.path().join("config.sqlite");
    register(&config, (&plan, &sha))?;
    let out = scan(&data.path().join("cache"), &config)?;
    assert!(out.issues.is_empty());
    let usage = |name: &str| out.entries.iter().find(|entry| entry.path.ends_with(name)).map(|entry| entry.claim.usage);
    assert!(matches!(usage("setup.exe"), Some(Usage::Released(Some(_)))));
    // 可回收候选旁的用户文件以及原配套凭据都必须保留。
    assert_eq!(usage("notes.txt"), Some(Usage::Unknown));
    assert_eq!(usage("installer-media.json"), Some(Usage::InUse));
    let note = fs::read(unknown)?;
    assert_eq!(note, b"keep");
    Ok(())
}

#[test]
fn cleanup_uses_the_wizard_lease_and_leaves_installation_records() -> io::Result<()> {
    in_test_home(
        "server::game_install::service::cache_scan::tests::cleanup_uses_the_wizard_lease_and_leaves_installation_records",
        release_in_user,
    )
}

fn release_in_user() -> io::Result<()> {
    let dirs = UserDirs::current()?;
    let data = dirs.open_data_dir()?;
    dirs.open_config_dir(&data)?;
    let (wizard, plan, sha) = Wizard::settled(&data)?;
    let cache = dirs.data_dir().join("cache");
    let config = dirs.config_dir().join(DATABASE_FILE);
    // 旧版逐单元路径仍依赖部署日志，不应要求提前存在持久凭据。
    register(&config, (&plan, &sha))?;
    let found = scan(&cache, &config)?;
    let setup = found.entries.iter().find(|item| item.path.ends_with("setup.exe")).expect("已核验的原始安装器");
    let request = CacheRelease::for_test(&cache, setup, true)?;
    let manager = DownloadManager::new().map_err(io::Error::other)?;
    let games = Service::for_user(&manager)?;
    let release = || games.cache_release(&manager, &cache, &request);
    // 独立向导持有同一 flock 时，
    // 宿主即使看到父任务终态也不能回收正文。
    let wizard_lock = installer::cache_lease(&wizard.task, true)?.expect("安装器锁已登记");
    let failed = release().expect_err("向导仍持锁");
    assert_eq!(failed.kind(), io::ErrorKind::WouldBlock);
    assert!(setup.path.is_file());
    drop(wizard_lock);
    assert!(release()?);
    assert!(!release()?);
    // 缓存回收只解绑本次选中的正文，
    // 不替代卸载或校验流程。
    assert!(descriptor(&wizard.final_root).join(layout::PREFIX).is_dir());
    assert!(descriptor(&wizard.task).join("plan.json").is_file());
    assert!(descriptor(&wizard.task).join("deploy.json").is_file());
    assert!(descriptor(&wizard.task).join("installer.lock").is_file());
    Ok(())
}
