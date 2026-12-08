//! 声明授权来自登记资源，磁盘写入权来自独立的原安装收据。
use super::super::{invalid, sql};
use crate::server::{
    config::DATABASE_FILE,
    database::{PinnedConnection, open_snapshot_in},
    filesystem::{UserDirs, open_existing},
    game_install::{guard, layout, registry::Installed, uninstall},
    resource_updater::game::{InstallSource, RecoveryScope},
    task_cache::local_child,
};
use rusqlite::{Connection, params};
use std::{fs::File, io, path::Path};

#[derive(Clone, Copy)]
pub(super) struct Registry<'a>(pub &'a Path, pub &'a Connection);

impl Registry<'_> {
    // 不从包名推导安装根。资源发布或迁移后仍需匹配同一受管目录名。
    pub fn declared(self, row: &Installed) -> io::Result<Option<InstallSource>> {
        match InstallSource::for_recovery(self.0, self.1, &row.game_id)? {
            Some(source) if source.folder != row.folder => Err(invalid("设置声明不属于此安装目录")),
            source => Ok(source),
        }
    }

    // 数据根可以是外接卷；受限 Game 子目录不能是单独挂载或外部路径别名。
    fn games(self) -> io::Result<File> {
        local_child(&open_existing(self.0)?, "Game".as_ref())
    }

    // 写锁只从当前数据根获取，不能用缓存路径在替代卷上登记同名任务。
    pub fn game_lock(self, id: &str) -> io::Result<File> {
        let dirs = UserDirs::current()?;
        if dirs.data_dir() != self.0 {
            return Err(invalid("游戏所在的数据位置已改变"));
        }
        guard::game_at(&local_child(&dirs.open_data_dir()?, "Game".as_ref())?, id)
    }

    // 没有启动过的任务不凭扫描留下锁文件；读取器另外核对叶子读前读后的印记。
    pub fn observe_lock(self, id: &str) -> io::Result<Option<File>> {
        let lease = guard::lookup_at(&self.games()?, id)?;
        lease.as_ref().map(guard::exclusive).transpose()?;
        Ok(lease)
    }

    pub fn task(self, row: &Installed) -> io::Result<File> {
        // 同一读事务承认原本体或已完成迁移的副本，不追随外部导入绑定。
        let statement = "SELECT body_id,migrated_body_id,EXISTS(SELECT 1 FROM game_removals WHERE job_id=?2)
            FROM game_installations WHERE game_id=?1 AND job_id=?2";
        let (original, moved, removing): (Option<[u8; 64]>, Option<[u8; 64]>, bool) =
            self.1.query_row(statement, params![row.game_id, row.job_id], |r| r.try_into()).map_err(sql)?;
        if removing {
            return Err(invalid("游戏有尚未完成的卸载，暂不能恢复设置"));
        }
        let (task, identity, _) = uninstall::recovery_binding(self.0, row)?;
        if ![original, moved].contains(&Some(identity)) {
            return Err(invalid("游戏本体或任务目录与已登记的原安装不符"));
        }
        Ok(task)
    }
}

// 发行渠道关联到外部正文时，仍只从原任务下的固定目录打开，不使用关联目标。
pub(super) fn scoped((task, row): (&File, &Installed), scope: RecoveryScope, lock: bool) -> io::Result<File> {
    let name = match scope {
        RecoveryScope::Game => row.folder.as_str(),
        RecoveryScope::Prefix => layout::PREFIX,
    };
    let root = local_child(task, name.as_ref())?;
    if lock && scope == RecoveryScope::Prefix {
        guard::exclusive(&root)?;
    }
    Ok(root)
}

// 只读事务固定登记与待卸载状态，整个绑定检查使用同一库快照。
pub(super) fn database(config: &Path) -> io::Result<PinnedConnection> {
    let dirs = UserDirs::current()?;
    if dirs.config_dir() != config {
        return Err(invalid("游戏登记所在的配置位置已改变"));
    }
    let db = open_snapshot_in(&dirs.open_config_root()?, DATABASE_FILE.as_ref()).map_err(io::Error::other)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; BEGIN DEFERRED").map_err(sql)?;
    Ok(db)
}
