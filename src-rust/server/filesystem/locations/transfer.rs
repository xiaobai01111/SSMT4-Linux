//! 先完成全部目标的跨卷复制，再逐目录发布；
//! 唯一的活动布局提交点是索引的原子替换。
//! 下载服务锁必须覆盖源校验、复制以及索引切换；否则两份数据库可能继续各自写入。
//! 迁移标记只用于识别未提交的目标副本，不能授权删除源目录或占用固定目录。

use super::{
    INDEX, METADATA, Paths, Plan,
    archive::{Archive, clear_marker},
    binding::{self, BoundRoot, Roots},
    copy,
    layout::{moves, targets, validate},
    stage::{Stage, staged, workspace},
    target::{PlannedTarget, Target, check_fixed_metadata, child, parent_path, require_free_fixed_slot},
};
use crate::server::{
    config,
    database::Database,
    download,
    filesystem::descriptor,
    game_install::uninstall::Rebind,
    metadata::{self, installs},
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

fn preflight(old: &Paths, new: &Paths, config_dir: &File) -> io::Result<()> {
    // 先拒绝不支持的库或孤立的 WAL；实际读取绑定到经认证的配置根。
    let present = config::database_file_exists(config_dir, crate::development_resources().is_some())?;
    let database = present.then(|| Database::open_read_only_in(config_dir)).transpose().map_err(io::Error::other)?;
    let db = database.as_ref().map(Database::read_connection).transpose().map_err(io::Error::other)?;
    // 外部下载目标继续使用原来的磁盘身份。只有实际移动的子树才影响恢复。
    let owners = [(&old.config, &new.config), (&old.logs, &new.logs), (&old.data, &new.data)];
    download::check_moving_targets(&old.data.join("cache"), db, |path| {
        owners.iter().find(|(from, _)| path.starts_with(from)).is_some_and(|(from, to)| from != to)
    })?;
    if let Some(db) = db {
        // 卸载凭据绑定原卷上的目录，不能先复制该登记，再让新卷猜测删除对象。
        crate::server::game_install::registry::check_removal_relocation(db)?;
        crate::server::game_install::check_external_update_relocation(db)?;
    }
    if old.data != new.data {
        // 游戏发布和整树恢复也按旧卷 inode 确认身份，不复制尚未结清的恢复现场。
        crate::server::resource_updater::check_relocation(&old.data)?;
        crate::server::proton::check_relocation(&old.data)?;
    }
    Ok(())
}

pub(super) struct Migration {
    pub lease: File,
    pub bindings: Option<installs::Relocation>,
    pub roots: Roots,
}

/// 整次迁移共用同一份计划和已认证的源句柄，发布过程中不随活动索引改变。
pub(super) struct Request<'a> {
    pub(super) home: &'a Path,
    pub(super) old: &'a Paths,
    pub(super) new: &'a Paths,
    pub(super) plan: &'a Plan,
    pub(super) before: &'a Roots,
    pub(super) source: &'a (File, File),
    pub(super) locations: &'a File,
}

impl Request<'_> {
    pub(super) fn migrate(&self, checkpoint: impl FnOnce(Vec<PlannedTarget>) -> io::Result<()>) -> io::Result<Migration> {
        let (old, new) = (self.old, self.new);
        validate(self.home, old, new)?;
        let id = &self.plan.id;
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-') {
            return Err(binding::unverified("migration", &old.data, "待办编号无效"));
        }
        let targets = targets(old, new)
            .map(|path| Target::verify(path, self.plan, Some(path) == new.logs.parent()))
            .collect::<io::Result<Vec<_>>>()?;
        let (lease, fixed_locations) = self.prepare_sources()?;
        check_attached(&targets)?;
        let bodies = self.capture_bodies()?;
        let fixed_metadata = old.logs.with_file_name(METADATA);
        let fixed_browser = metadata::browser_profile_root()?;
        let copy_legacy_profile = old.data != new.data && !metadata::has_fixed_browser_profile()?;
        let mut copier = copy::Context {
            paths: old,
            source: (&self.source.0, &self.source.1),
            fixed_metadata: &fixed_metadata,
            fixed_locations: &fixed_locations,
            fixed_browser: &fixed_browser,
            copy_legacy_profile,
            bodies,
        };
        let stages =
            targets.iter().map(|target| Stage::copy_target(target, (new, self.locations), &mut copier)).collect::<io::Result<Vec<_>>>()?;
        let stage_data = staged(&stages, &new.data, &self.source.0)?;
        let stage_config = staged(&stages, &new.config, &self.source.1)?;
        let stage_roots = (&stage_data, &stage_config);
        let roots = self.measure_targets(&targets, stage_roots)?;
        let bindings = self.prepare_bodies(stage_roots, copier.bodies)?;
        // 复制和重绑定期间目标可能被换走，提交待办前重新核对挂载。
        check_attached(&targets)?;
        // 中断后只允许重试改名前登记过的目标 inode。
        checkpoint(stages.iter().map(|stage| stage.target.checkpoint(&stage.directory)).collect::<io::Result<_>>()?)?;
        self.publish(stages, &roots, copy_legacy_profile)?;
        Ok(Migration { lease, bindings, roots })
    }

    // 每次确认都先检查数据根，再检查配置根；二者必须仍指向进入迁移时固定的对象。
    fn verify_source(&self) -> io::Result<()> {
        for (role, path, held) in [("data", &self.old.data, &self.source.0), ("config", &self.old.config, &self.source.1)] {
            let matches = binding::same(held, &binding::open_directory(role, path)?)?;
            if !matches {
                return Err(binding::changed(role, path));
            }
        }
        Ok(())
    }

    // 下载租约一旦取得便随已准备的来源返回，并继续持有到布局索引提交。
    fn prepare_sources(&self) -> io::Result<(File, PathBuf)> {
        self.verify_source()?;
        let (old, new) = (self.old, self.new);
        if old.data != new.data && Some(old.data.as_path()) == old.logs.parent() {
            check_fixed_metadata(&old.data.join(METADATA))?;
        }
        // 源数据库检查和复制不能与下载、安装进程的发布交错。
        let lease = download::lock_for_migration(&self.source.0)?;
        let fixed_locations = new.logs.with_file_name(INDEX);
        if old.data != new.data && Some(new.data.as_path()) == fixed_locations.parent() {
            require_free_fixed_slot(&descriptor(&self.source.0), &new.data, INDEX)?;
        }
        // 解绑日志保存原卷身份，配置与数据复制之前须先结清可恢复的隔离物。
        crate::server::cache_management::prepare_relocation(&self.plan.id)?;
        preflight(old, new, &self.source.1)?;
        self.verify_source()?;
        Ok((lease, fixed_locations))
    }

    fn capture_bodies(&self) -> io::Result<Rebind> {
        if self.old.data == self.new.data {
            return Ok(Default::default());
        }
        Rebind::capture(&self.old.data, &self.source.0, &self.source.1)
    }

    fn measure_targets(&self, targets: &[Target<'_>], (stage_data, stage_config): (&File, &File)) -> io::Result<Roots> {
        let (old, new, before) = (self.old, self.new, self.before);
        // 默认数据根保留原 inode；其余移动的根从暂存树提前取得最终身份。
        let target_data = targets
            .iter()
            .find(|target| target.path == new.data && target.fixed)
            .and_then(|target| target.original.as_ref())
            .unwrap_or(stage_data);
        // 未移动的根沿用完整旧凭据，不能因另一目录迁移而改写它的兼容投影。
        Ok(Roots {
            data: if old.data != new.data { BoundRoot::measure(&new.data, target_data, "data")? } else { before.data.clone() },
            config: if old.config != new.config { BoundRoot::measure(&new.config, stage_config, "config")? } else { before.config.clone() },
        })
    }

    // 目录副本的卸载凭据必须先于正式发布写入，稍后才在目标配置根结算。
    fn prepare_bodies(&self, (stage_data, stage_config): (&File, &File), bodies: Rebind) -> io::Result<Option<installs::Relocation>> {
        if self.old.data == self.new.data {
            return Ok(None);
        }
        self.verify_source()?;
        let staged_data_path = fs::read_link(descriptor(stage_data))?;
        installs::prepare_relocation((&self.old.data, &self.source.1), (&staged_data_path, stage_config), || {
            bodies.commit_copies(stage_data, stage_config)
        })
        .map(Some)
    }

    fn publish(&self, stages: Vec<Stage<'_>>, roots: &Roots, copy_legacy_profile: bool) -> io::Result<()> {
        for stage in stages {
            self.verify_source()?;
            stage.publish(&self.plan.id)?;
        }
        self.verify_source()?;
        let published_data = roots.data.open_verified(&self.new.data, "data")?;
        roots.config.open_verified(&self.new.config, "config")?;
        if copy_legacy_profile {
            // 仅首次迁入固定位置前，待办才可能仍携带一份旧档案。
            metadata::relocate_browser_profile((&self.old.data, &self.source.0), (&self.new.data, &published_data))?;
        }
        if self.old.data != self.new.data {
            super::super::storage_volume::reset_destination(self.locations, &self.new.data)?;
        }
        Ok(())
    }
}

fn check_attached(targets: &[Target<'_>]) -> io::Result<()> {
    targets.iter().try_for_each(Target::attached)
}

/// 本阶段仅整理已停用的目录，失败不撤销成功的数据切换。
pub(super) struct Published<'a> {
    pub(super) old: &'a Paths,
    pub(super) new: &'a Paths,
    pub(super) roots: &'a Roots,
    pub(super) locations: &'a File,
}

impl Published<'_> {
    pub(super) fn finish(&self, source_roots: &Roots, id: &str) -> io::Result<()> {
        let (old, new) = (self.old, self.new);
        // 分别核对活动与原有目录：配置继承关系不能替代这一步的逐项身份检查。
        let target_data = self.roots.data.open_verified(&new.data, "data")?;
        let target_config = self.roots.config.open_verified(&new.config, "config")?;
        let source_data = source_roots.data.open_verified(&old.data, "data")?;
        let source_config = source_roots.config.open_verified(&old.config, "config")?;
        self.clear_published_markers((&target_data, &target_config), id)?;
        let fixed_browser = metadata::browser_profile_root()?;
        let mut archived = None::<&Path>;
        for (source, _) in moves(old, new) {
            let fixed = Some(source) == new.logs.parent();
            if self.still_used(source, fixed)
                || fixed_browser.starts_with(source)
                || archived.is_some_and(|parent| source.starts_with(parent))
            {
                continue;
            }
            let directory = if source == old.data { &source_data } else { &source_config };
            self.archive((source, directory), fixed, id)?;
            archived = Some(source);
        }
        Ok(())
    }

    // 只有活动布局已经提交，目标副本才无需保留迁移中的标记。
    fn clear_published_markers(&self, (target_data, target_config): (&File, &File), id: &str) -> io::Result<()> {
        for target in targets(self.old, self.new) {
            let directory = if target == self.new.data { target_data } else { target_config };
            clear_marker(directory, id)?;
        }
        Ok(())
    }

    fn still_used(&self, source: &Path, fixed: bool) -> bool {
        [&self.new.data, &self.new.config].iter().any(|path| path.starts_with(source)) || (!fixed && self.new.logs.starts_with(source))
    }

    fn archive(&self, (path, directory): (&Path, &File), fixed: bool, id: &str) -> io::Result<()> {
        if fixed {
            check_fixed_metadata(&path.join(METADATA))?;
        }
        let parent = binding::open_directory("source-parent", parent_path(path)?)?;
        let current = child(&parent, path)?.ok_or_else(|| binding::changed("source", path))?;
        if !binding::same(directory, &current)? {
            return Err(binding::changed("source", path));
        }
        // 仍在检查的本轮目标被更换时，不归档任何剩余源目录。
        self.roots.data.open_verified(&self.new.data, "data")?;
        self.roots.config.open_verified(&self.new.config, "config")?;
        let workspace = workspace(path, self.new, (&parent, self.locations))?;
        Archive { path, source: directory, parent: &parent, workspace, fixed }.store(id)
    }
}
