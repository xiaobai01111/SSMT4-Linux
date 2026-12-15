//! 资源根锁覆盖初始化、核对、业务快照和发布。进入业务接口前先取得可核验的本地账本。

mod bootstrap;
mod bootstrap_receipt;
mod cache;
mod cache_scan;
mod command;
pub(super) mod disk;
pub(in crate::server) mod game;
mod gate;
mod git_source;
mod http_source;
mod journal;
pub(super) mod ledger;
pub(super) mod manifest;
pub(super) mod origins;
mod preview;
mod progress;
mod recovery;
mod requests;
mod restore;
mod runtime;
mod templates;
pub use runtime::validate_runtime;
#[cfg(test)]
mod tests;
mod update;

use crate::server::{
    StartupResources,
    config::Config,
    database::{self, Database},
    resource_version::ResourceVersion,
};
pub(crate) use cache::check_relocation;
pub(super) use cache::metadata_pending;
pub(crate) use cache_scan::{cache_recovery_ready, cache_release, cache_restore_candidate, cache_scan};
pub use command::{RESOURCE_UPDATE_USAGE, resource_command};
use disk::Disk;
use git_source::GitSource;
use ledger::Ledger;
pub(super) use recovery::manifest_publication;
use std::{borrow::BorrowMut, fmt, io, path::Path};

// 旧协议缺失的字段只能从可信的随包模板补充，不从当前目录或玩家的活动副本推测。
pub(super) fn bundled_manifest(path: &str) -> io::Result<Vec<u8>> {
    let (root, _) = crate::distribution::application()?.ok_or_else(|| io::Error::other("无法定位随程序分发的资源"))?;
    // 与初始化共用文件类型、清单名称和读取大小限制，不在查询时写入活动目录。
    templates::load(&root.join(templates::BUNDLE), path)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("缺少随包资源清单 {path}")))
}

/// 两种结果都保有布局和根锁，调用者不能在状态判断与恢复发布之间切换目标。
/// 缺失态保留数据库连接供运维使用，不以空账本取代旧证据。
/// 就绪态还包含本轮游戏登记进度，进度不会跨 Store 缓存。
pub(super) enum Access<D = Database> {
    Ready(Store<D>),
    Missing(Disk, D),
}

// 仅首次安装允许播种。全树接管先检查游戏数据，再登记；同一锁内不重复扫描。
#[derive(Clone, Copy)]
enum Games {
    Seed,
    Scan,
    Restored,
    Current,
}

pub(super) struct Store<D = Database> {
    // 活动账本已校验后才把目录句柄交给资源读取器。
    disk: Disk,
    // 状态查询借用宿主已迁移的连接；其他入口仍独立拥有连接。
    db: D,
    ledger: Ledger,
    games: Games,
}

fn invalid(message: impl fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

fn worktree_read_only() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "开发资源工作树为只读，不支持资源发布、恢复或本地 Git 操作")
}

fn require_installed_resources() -> io::Result<()> {
    if crate::server::development::storage_resources()?.is_some() {
        return Err(worktree_read_only());
    }
    Ok(())
}

impl Store {
    pub(super) fn for_user() -> io::Result<Self> {
        Self::access_user()?.ready()
    }

    pub(super) fn access_user() -> io::Result<Access> {
        use crate::server::filesystem::{UserDirs, locations};
        // 与桌面首启按同一次序取锁，避免并发入口把另一个进程刚创建的空库当成原库。
        let startup = locations::startup_gate()?;
        let _layout = locations::writer_session()?;
        // 独立配置盘上的数据库也不能先于资源写入所需的数据根核验而迁移。
        let data = if crate::development_resources().is_some() { None } else { Some(UserDirs::current()?.open_data_dir()?) };
        let config = Config::for_user()?;
        let db = database::for_config(&config)?;
        // 只串行化库的打开与迁移；等待资源锁或执行发布时不占用启动锁。
        drop(startup);
        Self::access_parts(Disk::open_current_in(config, true, data)?, db, Path::new(templates::BUNDLE))
    }

    // 只将获取目录租约时的争用交给下次复查；实际播种或回读的失败仍是业务错误。
    pub(super) fn startup(config: Config, db: &mut Database, wait: bool) -> io::Result<StartupResources> {
        let disk = match Disk::open_current(config, wait) {
            Err(e) if !wait && e.kind() == io::ErrorKind::WouldBlock => return Ok(StartupResources::Busy),
            result => result?,
        };
        Store::access_parts(disk, db, Path::new(templates::BUNDLE))?.prepare_startup()
    }

    // 隔离测试显式提供锁定根与 SQLite；与常规业务一样只接收就绪 Store。
    #[cfg(test)]
    fn from_parts(disk: Disk, db: Database, bundle: &Path) -> io::Result<Self> {
        Self::access_parts(disk, db, bundle)?.ready()
    }
}

impl<D: BorrowMut<Database>> Store<D> {
    fn access_parts(disk: Disk, mut db: D, bundle: &Path) -> io::Result<Access<D>> {
        if disk.is_worktree() {
            let ledger = Ledger::worktree(&disk)?;
            return Ok(Access::Ready(Self { disk, db, ledger, games: Games::Current }));
        }
        let Some((ledger, games)) = bootstrap::initialize(&disk, db.borrow_mut(), bundle)? else {
            return Ok(Access::Missing(disk, db));
        };
        let mut store = Self { disk, db, ledger, games };
        let recovered = store.recover_pending_games();
        if matches!(games, Games::Restored) {
            // 游戏发布可能先于账本接管，只有复核实际树后才允许进入正常展示。
            // 只有在整树（含未决游戏发布）已核验并登记后才改变持久阶段。
            if bootstrap::returned(recovered)?.is_none() {
                return Ok(Access::Missing(store.disk, store.db));
            }
        } else {
            recovered?;
        }
        Ok(Access::Ready(store))
    }

    fn recover_pending_games(&mut self) -> io::Result<()> {
        // 接管整棵返回树与当前活动游戏的增量发布都沿用原业务的登记屏障。
        match self.games {
            Games::Restored => self.initialize_games(),
            _ => game::recover(self),
        }
    }

    // 手动放回及原子替换后的崩溃重启共用此顺序，最后一个持久化操作才允许 ready。
    fn adopt_restored(&mut self) -> io::Result<()> {
        game::recover(self)?;
        game::verify_returned(&self.disk)?;
        game::adopt(self)?;
        self.disk.sync_root_name()?;
        restore::reap_returned(&self.disk)?;
        journal::discard(&self.disk)?;
        // 即使重启时只看见旧日志已消失，也要补同步上次解绑操作，才可持久标记 ready。
        self.disk.cache()?.sync_all()?;
        bootstrap::complete_restoration(self.db.borrow_mut())
    }

    // 目录在资源锁内不被应用并发变更，完成登记可供这一 Store 的下游直接读取。
    fn initialize_games(&mut self) -> io::Result<()> {
        match self.games {
            Games::Seed => {
                game::initialize(self)?;
                bootstrap::complete_seeding(self.db.borrow_mut())?;
            }
            Games::Scan => game::adopt(self)?,
            Games::Current => return Ok(()),
            Games::Restored => self.adopt_restored()?,
        }
        self.games = Games::Current;
        Ok(())
    }
}

impl Store {
    pub(super) fn contents(&self, path: &str) -> io::Result<Vec<u8>> {
        // 软件读者使用同一目录锁；用户在查询期间直接编辑文件时也重新核对。
        let version = self.ledger.version(path)?.ok_or_else(|| invalid(format!("账本未登记 {path}")))?;
        self.ledger.checked_bytes(&self.disk, path, version)
    }

    pub(super) fn root_directory(&self) -> &std::fs::File {
        self.disk.root()
    }

    /// 调用方可在核对活动来源后写入其缓存，资源根锁仍由此 Store 持有。
    pub(super) fn database_mut(&mut self) -> &mut Database {
        &mut self.db
    }

    pub(super) fn into_database(self) -> Database {
        self.db
    }
}

impl<D> Access<D> {
    fn ready(self) -> io::Result<Store<D>> {
        match self {
            Self::Ready(store) => Ok(store),
            Self::Missing(..) => {
                Err(io::Error::new(io::ErrorKind::NotFound, "活动 resource 目录缺失或未就绪，请检查目录或在资源检测中全量拉取"))
            }
        }
    }
}

impl<D: BorrowMut<Database>> Access<D> {
    /// 启动时仍可使用用户数据库。缺失态不进入任何可能播种分发文件的业务接口。
    pub(super) fn prepare_startup(&mut self) -> io::Result<StartupResources> {
        match self {
            Self::Ready(store) => store.initialize_games().map(|()| StartupResources::Ready),
            Self::Missing(..) => Ok(StartupResources::Missing),
        }
    }
}

impl update::Publisher for Store {
    fn version(&self, path: &str) -> io::Result<Option<ResourceVersion>> {
        let version = self.ledger.version(path)?;
        // 索引首次登记的子项可能与用户自建文件同名，下载前就报告冲突。
        if version.is_none() && self.disk.read_bytes(path)?.is_some() {
            return Err(invalid(format!("未登记的活动文件已存在：{path}")));
        }
        Ok(version)
    }

    fn publish(&mut self, path: &str, bytes: &[u8], version: ResourceVersion) -> io::Result<()> {
        self.disk.require_writable()?;
        // 发布函数在同一把锁下再次读取活动文件，旧候选不得覆盖后来的高版本。
        if path == manifest::INDEX {
            let index = manifest::Index::from_bytes(bytes)?;
            // 跨世代只发生在总索引从历史整数首次切换到点分版本时。
            let migration = matches!((self.ledger.version(path)?, version), (Some(ResourceVersion::Legacy(_)), ResourceVersion::SemVer(_)));
            // 跨发布世代时保留现有镜像；省略来源的上游则始终继承本地配置。
            if (migration || index.sources.is_none())
                && let Some(candidate) = origins::with_sources(bytes, &self.contents(path)?, index)?
            {
                return journal::publish(self, path, (&candidate, version));
            }
        }
        journal::publish(self, path, (bytes, version))
    }
}

/// 显式提供开发仓库及引用。回执只在最后一项发布结束后生成，包含本轮实际提交。
pub fn update_resources_from_git(repo: &Path, reference: &str, out: impl io::Write) -> io::Result<()> {
    require_installed_resources()?;
    let source = GitSource::pin(repo, reference)?;
    let receipt = publish(Store::for_user()?, &source, source.commit_id())?;
    Ok(serde_json::to_writer(out, &receipt)?)
}

// 本地开发仓库与正式来源都复用同一个恢复、降级保护和逐项发布流程。
fn publish(store: Store, source: &impl git_source::Source, commit: &str) -> io::Result<serde_json::Value> {
    publish_confirmed(store, source, (commit, runtime::Approval::Direct))
}

fn publish_confirmed(
    mut store: Store,
    source: &impl git_source::Source,
    (commit, approval): (&str, runtime::Approval<'_>),
) -> io::Result<serde_json::Value> {
    store.disk.require_writable()?;
    // 同版自动发现也可能登记新项，回执按本地账本的实际变化而非总索引版本判断。
    let before = store.ledger.clone();
    let target = runtime::prepare(source, commit, approval)?;
    update::apply(source, &mut store, usize::from(target.is_some()))?;
    let games_changed = game::apply(source, &mut store)?;
    let runtime_changed = runtime::publish(target)?;
    Ok(serde_json::json!({
        "commit": commit, "changed": runtime_changed || games_changed || before != store.ledger,
        "restartRequired":runtime_changed, "package": store.package()?
    }))
}
