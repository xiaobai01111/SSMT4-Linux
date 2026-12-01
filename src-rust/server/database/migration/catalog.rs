//! 每个基线只初始化空库；已有库沿首条真实历史所属的路径继续升级。

use super::{DatabaseError, DatabaseResult, history, snapshot::Schema};
use refinery_core::{Migration, Runner};
use rusqlite::Connection;
use std::sync::{LazyLock, OnceLock};

// 来源只在构建时展开；改变当前目录不能改变二进制接受的历史。
include!(concat!(env!("OUT_DIR"), "/database_migrations.rs"));

type Files<'a> = &'a [(&'a str, &'a str)];

// 未标记的旧库由其已隔离的路径决定环境；新开发库携带可识别的 SQLite 文件标记。
// 此标记不参与版本编号，不能用来跳过 Refinery 的校验和检查。
const DEV_DATABASE_ID: i32 = 0x5353_4d44;

// 两个清单分开初始化；生产模式不能因检查开发清单失败而停止启动。
static PRODUCTION: LazyLock<DatabaseResult<Catalog>> = LazyLock::new(|| Catalog::new(BASELINES, (RELEASES, &[]), "生产"));
#[cfg(ssmt4_database_dev)]
static DEVELOPMENT_CATALOG: LazyLock<DatabaseResult<Catalog>> = LazyLock::new(|| Catalog::new(BASELINES, (RELEASES, DEVELOPMENT), "开发"));

// 当前头版本由构建目录决定；读恢复层无需为了版本常量先重放 SQL。
pub(super) fn current_version() -> usize {
    #[cfg(ssmt4_database_dev)]
    if crate::development_resources().is_some() {
        return DEVELOPMENT_VERSION;
    }
    RELEASE_VERSION
}

pub(super) fn active() -> DatabaseResult<&'static Catalog> {
    #[cfg(ssmt4_database_dev)]
    if crate::development_resources().is_some() {
        return catalog_ref(&DEVELOPMENT_CATALOG);
    }
    catalog_ref(&PRODUCTION)
}

fn catalog_ref(catalog: &'static DatabaseResult<Catalog>) -> DatabaseResult<&'static Catalog> {
    // LazyLock 保留首次错误，调用者添加阶段而不回退到别的环境。
    catalog.as_ref().map_err(|cause| DatabaseError::new("打开迁移清单", cause.to_string()))
}

// 同一个逻辑版本可以有不同的锚点，但每条路径只保留一条该版本的记录。
pub(super) struct Catalog {
    // 按起点升序排列，最晚的候选基线用于新库，其他路径用于真实历史。
    pub(super) routes: Vec<Runner>,
    pub(super) mode: &'static str,
    pub(super) target: i32,
    pub(super) minimum: i32,
    pub(super) baseline: i32,
    pub(super) reference: OnceLock<DatabaseResult<Schema>>,
}

// 先校验历史确为路径前缀，才能用长度截取待执行项；长度本身不是数据库版本。
pub(super) struct State<'a> {
    pub(super) runner: &'a Runner,
    pub(super) applied: usize,
}

impl State<'_> {
    pub(super) fn version(&self) -> i32 {
        self.runner.get_migrations()[..self.applied].last().map_or(0, Migration::version)
    }

    pub(super) fn pending(&self) -> &[Migration] {
        &self.runner.get_migrations()[self.applied..]
    }
}

impl Catalog {
    pub(super) fn new(baselines: Files<'_>, (releases, dev): (Files<'_>, Files<'_>), mode: &'static str) -> DatabaseResult<Self> {
        let anchors = sorted(baselines)?;
        // 不能用开发状态作为可发布的建库起点。
        let minimum = anchors.first().ok_or_else(|| invalid("缺少建库基线"))?.version();
        let baseline = anchors.last().map_or(minimum, Migration::version);
        let mut upgrades = sorted(releases)?;
        let released = upgrades.last().map_or(minimum, Migration::version);
        if baseline > released || upgrades.first().is_some_and(|item| item.version() <= minimum) {
            return Err(invalid("候选基线必须对应已定义的正式版本"));
        }
        // 基线可缩短首次建库，既不能删除先前升级路径也不能跨过未来版本。
        // 只有构建产物的命名空间决定 dev SQL 是否存在，不读取工作目录中的 SQL。
        upgrades.extend(sorted(dev)?);
        let target = upgrades.last().map_or(minimum, Migration::version);
        let routes = anchors.into_iter().map(|anchor| route(anchor, &upgrades)).collect::<DatabaseResult<Vec<_>>>()?;
        Ok(Self { routes, mode, target, minimum, baseline, reference: OnceLock::new() })
    }

    pub(super) fn fresh(&self) -> &Runner {
        // 构建清单至少有一个基线，最后一个是新库的最短路径。
        &self.routes[self.routes.len() - 1]
    }

    pub(super) fn reference_route(&self, version: i32) -> &Runner {
        // 使用该版本已发布的最新基线，避免为结构检查重放更早的升级。
        self.routes.iter().rev().find(|runner| runner.get_migrations()[0].version() <= version).unwrap_or_else(|| self.fresh())
    }

    pub(super) fn inspect(&self, db: &Connection) -> DatabaseResult<State<'_>> {
        self.check_environment(db)?;
        let history = history::applied(db)?;
        let Some(first) = history.first() else {
            return Ok(State { runner: self.fresh(), applied: 0 });
        };
        let version = history.last().map_or(0, Migration::version);
        // 高于构建的版本不可解释为错名或损坏；保留它供较新版应用使用。
        if version > self.target {
            let advice = self.advice("请使用较新构建");
            return Err(incompatible("数据库版本较新", format!("V{version} 高于 V{}；{advice}", self.target)));
        }
        let runner = self.route_for(first)?;
        // 不能接受缺号的已应用历史，即使后续版本与对应 SQL 的校验和一致。
        let expected = runner.get_migrations();
        for (index, actual) in history.iter().enumerate() {
            let next = expected.get(index);
            match next {
                Some(item) if item == actual => (),
                Some(item) if item.version() == actual.version() => {
                    return Err(self.mismatch(actual.version()));
                }
                _ => {
                    return Err(DatabaseError::new("迁移历史不连续", format!("V{} 之前有缺失的版本", actual.version())));
                }
            }
        }
        Ok(State { runner, applied: history.len() })
    }

    fn route_for(&self, first: &Migration) -> DatabaseResult<&Runner> {
        // 退役的 baseline 虽也从 V1 开始，但不属于 launcher 系列。
        if first.version() < self.minimum || (first.version() == 1 && first.name() == "baseline") {
            return Err(incompatible(
                "旧版数据库需要手动重建",
                format!(
                    "V{} 的迁移系列不受支持；请先备份并移开原 ssmt4.sqlite3 及其伴随文件。没有已验证的中间发行版；保留原件供旧版应用使用",
                    first.version(),
                ),
            ));
        }
        if let Some(runner) = self.routes.iter().find(|runner| runner.get_migrations()[0] == *first) {
            return Ok(runner);
        }
        let known = self.routes.iter().any(|runner| runner.get_migrations()[0].version() == first.version());
        if known {
            return Err(self.mismatch(first.version()));
        }
        Err(incompatible("迁移历史不连续", format!("V{} 不是受支持的起点；请保留原库", first.version())))
    }

    fn advice(&self, production: &'static str) -> &'static str {
        // 生产包没有开发重建入口，因此生产错误也不建议该操作。
        #[cfg(ssmt4_database_dev)]
        if self.mode == "开发" {
            return "还原已应用的开发 SQL 后追加兼容迁移，或退出桌面后使用 db dev-reset --confirm 保留原库并重建";
        }
        production
    }

    fn mismatch(&self, version: i32) -> DatabaseError {
        let reason = self.advice("迁移名称或校验和与构建不符；请使用匹配的发行版，不要编辑迁移历史");
        incompatible("迁移历史不匹配", format!("V{version}: {reason}"))
    }

    fn check_environment(&self, db: &Connection) -> DatabaseResult<()> {
        if self.matches_environment(db)? {
            return Ok(());
        }
        Err(incompatible("数据库环境不匹配", "开发数据库不能用于生产；请检查活动配置目录和文件来源".into()))
    }

    pub(super) fn matches_environment(&self, db: &Connection) -> DatabaseResult<bool> {
        let marker = application_id(db)?;
        Ok(marker == 0 || (self.mode == "开发" && marker == DEV_DATABASE_ID))
    }

    pub(super) fn label_development(&self, db: &Connection) -> DatabaseResult<()> {
        // 升级前的工作树库可能尚无环境标记；对当前库只补记一次。
        if self.mode == "开发" && application_id(db)? == 0 {
            db.pragma_update(None, "application_id", DEV_DATABASE_ID)?;
        }
        Ok(())
    }
}

fn invalid(reason: impl Into<String>) -> DatabaseError {
    DatabaseError::new("校验迁移清单", reason.into())
}

// 恢复层识别 Unsupported，不向不兼容数据库签发替换授权。
fn incompatible(stage: &str, reason: String) -> DatabaseError {
    DatabaseError::new(stage, std::io::Error::new(std::io::ErrorKind::Unsupported, reason))
}

fn application_id(db: &Connection) -> DatabaseResult<i32> {
    Ok(db.pragma_query_value(None, "application_id", super::super::first_column)?)
}

// 开发与生产共用建库基线；引导助手不能把未由开发宿主接管的库当作开发档案。
#[cfg(ssmt4_database_dev)]
pub(in crate::server::database) fn require_development_marker(db: &Connection) -> DatabaseResult<()> {
    if application_id(db)? != DEV_DATABASE_ID {
        return Err(incompatible("开发数据库尚未初始化", "请先启动开发桌面或执行 db dev-migrate".into()));
    }
    Ok(())
}

fn sorted(files: Files<'_>) -> DatabaseResult<Vec<Migration>> {
    // 历史使用 Refinery 的版本、名称和 SQL 内容校验，不在读取时重新拼装记录。
    let mut items = files.iter().map(|&(name, sql)| from_file(name, sql)).collect::<DatabaseResult<Vec<_>>>()?;
    items.sort_by_key(Migration::version);
    if items.windows(2).any(|pair| pair[0].version() == pair[1].version()) {
        return Err(invalid("重复版本"));
    }
    Ok(items)
}

pub(super) fn from_file(filename: &str, sql: &str) -> DatabaseResult<Migration> {
    // Refinery 还支持 U 前缀；这里只接受发布管道能冻结的 V 系列。
    let invalid = || invalid(format!("迁移文件名无效：{filename}"));
    let item = Migration::unapplied(filename, sql).map_err(|_| invalid())?;
    let name = item.name();
    let canonical = format!("V{}__{name}.sql", item.version());
    if item.version() <= 0 || canonical != filename || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
        return Err(invalid());
    }
    Ok(item)
}

fn route(anchor: Migration, upgrades: &[Migration]) -> DatabaseResult<Runner> {
    // 空库从完整基线开始，晚于它的正式升级和开发脚本才需要执行。
    let floor = anchor.version();
    let mut items = vec![anchor];
    items.extend(upgrades.iter().filter(|item| item.version() > floor).cloned());
    checked_runner(&items)
}

fn checked_runner(items: &[Migration]) -> DatabaseResult<Runner> {
    let floor = items[0].version();
    if (floor..).zip(items).any(|(version, item)| version != item.version()) {
        return Err(invalid(format!("从 V{floor} 开始的路径有缺失或重复的版本")));
    }
    // Refinery 逐项记录日志，但 SQLite 外层事务负责整批提交或回滚。
    Ok(Runner::new(items))
}
