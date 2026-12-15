//! SQLite 写锁串行化查重、公共编号分配和发布；按游戏和会话加锁由服务负责。
//!
//! 提交只登记定位关系；不生成受管安装、下载历史或外部路径写授权。

use super::{
    Binding, RuntimeMode, Spec, entry, invalid, recovery,
    source::{self, Source},
    windows, workspace,
};
use crate::server::{
    database::first_column,
    filesystem::{UserDirs, fixed_logs_path},
    game_install::{layout, manifest, registry},
    game_launch::profile,
    metadata,
};
use rusqlite::{Connection, Row, TransactionBehavior, params};
use std::{
    io,
    path::{Path, PathBuf},
};

const INSERT_BINDING: &str = "INSERT INTO game_directory_imports
    (game_id,job_id,folder,root,root_id,channel,entry,workspace_token,prefix_launcher,drive_relative)
    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)";

// 跟随当前受管登记核对原任务号、冻结名称及渠道，不能用新一代或待删除收据代替。
fn receipt(db: &Connection, game: &str, expected: (i64, &str, &str)) -> io::Result<Option<registry::Installed>> {
    let Some(row) =
        registry::lookup(db, game)?.filter(|r| r.prefix_entry().is_some() && (r.job_id, r.folder.as_str(), r.channel.as_str()) == expected)
    else {
        return Ok(None);
    };
    let removing: bool =
        db.query_row("SELECT EXISTS(SELECT 1 FROM game_removals WHERE job_id=?1)", [row.job_id], first_column).map_err(io::Error::other)?;
    Ok((!removing).then_some(row))
}

// 只按数据库登记读取，不触发目录恢复或新建工作区。
pub(crate) fn lookup(db: &Connection, id: &str) -> io::Result<Option<Binding>> {
    let Some(mut binding) = stored(db, id)? else { return Ok(None) };
    // 同样检查历史登记，不能让数据库中的绝对路径或折叠点段进入启动参数。
    if !binding.associated() || !binding.entry.is_empty() {
        manifest::validate_import_path(&binding.entry)?;
    }
    // 物理收据可暂时失效；关联模式仍由原工作区令牌决定。
    binding.receipt = binding.linked_receipt(db, id)?;
    if let Some(path) = &binding.drive_relative {
        manifest::validate_path(path)?;
    }
    Ok(Some(binding))
}

// 解绑与恢复读回不检查磁盘，避免把离线登记当成已经删除。
pub(super) fn stored(db: &Connection, id: &str) -> io::Result<Option<Binding>> {
    let mut query = db.prepare("SELECT * FROM game_directory_imports WHERE game_id=?1").map_err(io::Error::other)?;
    let mut rows = query.query([id]).map_err(io::Error::other)?;
    let row = rows.next().map_err(io::Error::other)?;
    row.map(binding_from_row).transpose()
}

// 对列名取值，不将列顺序或 SQL 文本的表示方式写进恢复协议。
pub(super) fn binding_from_row(row: &Row<'_>) -> io::Result<Binding> {
    let job_id = row.get("job_id").map_err(io::Error::other)?;
    let folder = row.get("folder").map_err(io::Error::other)?;
    let root: String = row.get("root").map_err(io::Error::other)?;
    let root_id = row.get("root_id").map_err(io::Error::other)?;
    let channel = row.get("channel").map_err(io::Error::other)?;
    let entry = row.get("entry").map_err(io::Error::other)?;
    let workspace_token = row.get("workspace_token").map_err(io::Error::other)?;
    let launcher: Option<String> = row.get("prefix_launcher").map_err(io::Error::other)?;
    let launcher = launcher.as_deref().map(serde_json::from_str).transpose()?;
    let drive_relative = row.get("drive_relative").map_err(io::Error::other)?;
    Ok(Binding { job_id, folder, root: root.into(), root_id, channel, entry, workspace_token, launcher, receipt: None, drive_relative })
}

/// 同一游戏的在线重提和创建走同一写事务，避免并行窗口得到两个编号。
pub(crate) fn bind(db: &mut Connection, cache: &Path, spec: Spec<'_>) -> io::Result<()> {
    validate(&spec)?;
    let source = Source::select(spec.root)?;
    // 关联正文和冻结的发行商启动器都不能替换实际启动命令。
    let sync_entry = spec.explicit_entry && spec.associated.is_none() && spec.launcher.is_none();
    if sync_entry {
        // 与普通保存保持同一锁序。若仍有旧版配置，先迁移，再在事务内取最新值。
        profile::load(db, spec.game)?;
    }
    let selected = Selected { spec, source, cache, data: UserDirs::current()?.data_dir(), sync_entry };
    // 同一把写锁覆盖可信前态、编号分配和登记，不能与另一次更正交错。
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(io::Error::other)?;
    let change = selected.stage(&tx)?;
    let committed = tx.commit();
    committed.map_err(io::Error::other)?;
    change.confirm(db, selected.spec.game)
}

/// 传入旧任务号不会解除以后同一游戏的另一代绑定。
pub(crate) fn forget(db: &mut Connection, game: &str, job_id: i64) -> io::Result<()> {
    UserDirs::current()?.open_data_dir()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(io::Error::other)?;
    let Some(binding) = stored(&tx, game)? else { return Ok(()) };
    if job_id != binding.job_id {
        return Err(invalid("游戏绑定已变化，请刷新后重试"));
    }
    // 未跟踪的旧登记仍可解绑；跟踪时只比较逻辑前态，不要求外盘在线。
    let change = if metadata::initialized()? {
        metadata::prepare_deletion((recovery::KIND, game), || recovery::value(game, &binding))?;
        metadata::prepared_deletion(recovery::KIND, game)?
    } else {
        None
    };
    let sql = "DELETE FROM game_directory_imports WHERE game_id=?1 AND job_id=?2";
    let deleted = tx.execute(sql, params![game, job_id]);
    require_one(deleted, "解除绑定期间登记已变化")?;
    binding.detach()?;
    let committed = tx.commit();
    committed.map_err(io::Error::other)?;
    recovery::Pending::binding(change).confirm(db, game)
}

fn require_one(changed: rusqlite::Result<usize>, message: &str) -> io::Result<()> {
    // 更新语句若没有命中登记，不能以无变化的回读冒充本次业务提交。
    if changed.map_err(io::Error::other)? != 1 {
        return Err(invalid(message));
    }
    Ok(())
}

// 用户只能选资源认可的名称；相对入口与工作区保留目录分开验证。
pub(super) fn validate(spec: &Spec<'_>) -> io::Result<()> {
    if !manifest::valid_id(spec.game) || !manifest::valid_choice(spec.channel) {
        return Err(invalid("游戏标识或导入渠道无效"));
    }
    layout::check_folder(spec.folder)?;
    if spec.associated.is_none() && matches!(manifest::component_key(spec.folder).as_str(), "mod" | "cache") {
        return Err(invalid("游戏文件夹不能与工作区的保留目录重名"));
    }
    spec.validate_entry()
}

struct Selected<'a> {
    spec: Spec<'a>,
    source: Source,
    cache: &'a Path,
    data: PathBuf,
    sync_entry: bool,
}

impl Selected<'_> {
    fn check_entry(&self, directory: &std::fs::File, mode: RuntimeMode) -> io::Result<()> {
        entry::selected(directory, self.spec.entry, mode).require_ready()
    }

    fn stage(&self, db: &Connection) -> io::Result<recovery::Pending> {
        let game = self.spec.game;
        let old = lookup(db, game)?;
        if let Some(binding) = &old {
            self.check_existing(binding)?;
        }
        let mode = self.spec.mode(db)?;
        self.check_entry(&self.source.directory, mode)?;
        let protect = metadata::initialized()?;
        let before = old.as_ref().filter(|_| protect).map(|b| recovery::value(game, b)).transpose()?;
        // 即使登记路径未变，重新确认也能修正旧自定义路径。失败时两行一起回滚。
        let profile = if self.sync_entry { profile::sync_executable(db, game, &self.source.path.join(self.spec.entry))? } else { None };
        let current = self.apply(db, old.as_ref())?;
        let directory = recovery::verify_binding(&self.data, game, &current)?;
        self.check_entry(&directory, mode)?;
        // 映射发布失败时，没有可供后续认可的业务提交。
        if !protect {
            return Ok(recovery::Pending::default());
        }
        let after = recovery::value(game, &current)?;
        recovery::Pending::prepare((db, game), (before.as_ref(), &after), profile.as_ref())
    }

    fn apply(&self, db: &Connection, old: Option<&Binding>) -> io::Result<Binding> {
        let created = if let Some(existing) = old {
            self.refresh(db, existing)?;
            None
        } else {
            let binding = self.new_binding(db)?;
            // SQL 拒绝冲突时还未发布 Game 正式工作区或正文映射。
            binding.insert(db, self.spec.game)?;
            Some(binding)
        };
        let current = lookup(db, self.spec.game)?.ok_or_else(|| invalid("绑定期间登记消失"))?;
        if let Some(binding) = created {
            binding.publish(&current)?;
        }
        Ok(current)
    }

    fn refresh(&self, db: &Connection, old: &Binding) -> io::Result<()> {
        let spec = &self.spec;
        if spec.entry.is_empty() || old.entry == spec.entry {
            // 关联省略可选入口时保留原值；重复提交也不刷新冻结的启动器。
            return Ok(());
        }
        // 用户可能改正仍存在的错误 EXE；新入口已在同一固定源根中校验。
        let updated = db.execute("UPDATE game_directory_imports SET entry=?1 WHERE game_id=?2", params![spec.entry, spec.game]);
        require_one(updated, "更正入口期间登记已变化")
    }

    fn check_existing(&self, old: &Binding) -> io::Result<()> {
        // 更正只能改入口，不重新授权原根、渠道、任务或冻结的启动器。
        let association = old.associated().then_some(old.job_id);
        let root = old.root_at(&self.data);
        old.inspect(&self.data, &root, None).0.allow_missing_entry()?;
        let confirmed = (self.source.path.as_path(), self.source.id, self.spec.channel, self.spec.folder, self.spec.associated);
        if (root.as_ref(), old.root_id, old.channel.as_str(), old.folder.as_str(), association) != confirmed {
            return Err(invalid("此游戏已有不同绑定，不能覆盖目录身份、渠道或任务"));
        }
        Ok(())
    }

    // 有受管本体且不是 C: 启动器时，下载登记仍独占该游戏。
    fn association(&self, db: &Connection) -> io::Result<Option<registry::Installed>> {
        let spec = &self.spec;
        if let Some(job) = spec.associated {
            let row = receipt(db, spec.game, (job, spec.folder, spec.channel))?;
            return row.map(Some).ok_or_else(|| invalid("未找到同一任务、渠道的受管 C: 启动器"));
        }
        if registry::lookup(db, spec.game)?.is_some() {
            return Err(invalid("已受管安装的游戏不能创建独立导入工作区"));
        }
        Ok(None)
    }

    fn new_binding(&self, db: &Connection) -> io::Result<Binding> {
        let spec = &self.spec;
        // 关联收据只提供定位；正文依然须逐项核对目录身份和重叠。
        let receipt = self.association(db)?;
        let root = (self.source.path.as_path(), &self.source.id);
        let drive_relative = receipt
            .as_ref()
            .map(|row| windows::body_location(&self.data, row, root).map_err(|e| source::mapping_error(&e).error()))
            .transpose()?
            .flatten();
        check_location(&self.data, root.0, drive_relative).map_err(|e| source::mapping_error(&e).error())?;
        check_overlap(db, (&self.data, spec.game), root)?;
        let (job_id, workspace_token) = self.task_slot(db, receipt.as_ref())?;
        let launcher = if receipt.is_none() { spec.launcher } else { None };
        Ok(Binding {
            job_id,
            folder: spec.folder.into(),
            root: self.source.path.clone(),
            root_id: self.source.id,
            channel: spec.channel.into(),
            entry: spec.entry.into(),
            workspace_token,
            launcher: launcher.cloned(),
            receipt,
            drive_relative: drive_relative.map(str::to_owned),
        })
    }

    // 关联沿用原任务；只有独立任务分配共享编号并签发工作区令牌。
    fn task_slot(&self, db: &Connection, receipt: Option<&registry::Installed>) -> io::Result<(i64, Option<String>)> {
        if let Some(row) = receipt {
            return Ok((row.job_id, None));
        }
        let job = layout::allocate(self.cache, db)
            .map_err(|e| if e.kind() == io::ErrorKind::PermissionDenied { source::probe_error(&e).error() } else { e })?;
        Ok((job, Some(uuid::Uuid::new_v4().simple().to_string())))
    }
}

pub(super) fn check_location(data: &Path, root: &Path, drive_relative: Option<&str>) -> io::Result<()> {
    // 配置和日志可以与主数据分居；唯一例外是原收据的 C: 正文子目录。
    let config = UserDirs::current()?.config_dir();
    if (drive_relative.is_none() && source::overlaps(root, data)?)
        || source::overlaps(root, &config)?
        || source::overlaps(root, &fixed_logs_path()?)?
    {
        return Err(invalid("外部游戏根与启动器的受管目录重叠"));
    }
    Ok(())
}

// 路径可离线，但旧记录仍占其路径和外部对象身份。
pub(super) fn check_overlap(db: &Connection, (data, game): (&Path, &str), (root, identity): (&Path, &source::Identity)) -> io::Result<()> {
    let sql = "SELECT root,root_id,job_id,drive_relative FROM game_directory_imports WHERE game_id<>?1";
    let mut query = db.prepare(sql).map_err(io::Error::other)?;
    let rows = query.query_map([game], |r| r.try_into()).map_err(io::Error::other)?;
    for row in rows {
        // 必须先重新定位旧根，即使行中的固定身份稍后已足以证明重叠。
        let (stored, id, job, relative): (String, source::Identity, i64, Option<String>) = row.map_err(io::Error::other)?;
        let other = recorded_root(data, job, (stored, relative))?;
        if *identity == id || source::overlaps(root, &other).map_err(|e| source::probe_error(&e).error())? {
            return Err(invalid("外部游戏根与已有绑定相同或重叠"));
        }
    }
    Ok(())
}

fn recorded_root(data: &Path, job: i64, (stored, relative): (String, Option<String>)) -> io::Result<PathBuf> {
    // 相对名可能来自旧库；不以未验证的路径读取另一个任务。
    if let Some(relative) = relative {
        manifest::validate_path(&relative)?;
        return Ok(windows::drive_path(data, job).join(relative));
    }
    Ok(PathBuf::from(stored))
}

impl Binding {
    pub(super) fn linked_receipt(&self, db: &Connection, game: &str) -> io::Result<Option<registry::Installed>> {
        if self.associated() {
            return receipt(db, game, (self.job_id, &self.folder, &self.channel));
        }
        Ok(None)
    }

    fn publish(&self, current: &Self) -> io::Result<()> {
        // 只能发布这次选择的路径，不能用 INSERT 后被改写的值创建映射。
        if self != current {
            return Err(invalid("外部目录登记回读不匹配"));
        }
        if let Some(token) = self.workspace_token.as_deref() {
            return layout::game_root()
                .and_then(|root| workspace::publish(&root, self, token))
                .map_err(|e| source::mapping_error(&e).error());
        }
        Ok(())
    }

    fn detach(&self) -> io::Result<()> {
        // 外盘可离线；只解绑有独立令牌的映射，绝不修改关联的 Prefix。
        if let Some(token) = self.workspace_token.as_deref() {
            return workspace::detach(&UserDirs::current()?.data_dir(), self, token);
        }
        Ok(())
    }

    // 目录身份固定宽度存储，版本和下载计划刻意不进入这张表。
    pub(super) fn insert(&self, db: &Connection, game: &str) -> io::Result<()> {
        let root = self.root.to_str().ok_or_else(|| invalid("外部游戏根无法用 UTF-8 表示"))?;
        let launcher = self.launcher.as_ref().map(serde_json::to_string).transpose()?;
        let inserted = db.execute(
            INSERT_BINDING,
            params![
                game,
                self.job_id,
                self.folder,
                root,
                self.root_id,
                self.channel,
                self.entry,
                self.workspace_token,
                launcher,
                self.drive_relative
            ],
        );
        require_one(inserted, "外部目录登记未插入")
    }
}
