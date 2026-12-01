//! 禁用时只回收活动数据根下由游戏任务独占的运行时树。

use super::deploy::Versions;
use crate::server::{
    filesystem::{UserDirs, clear_directory, open_existing, remove_held_dir},
    game_install::guard,
    task_cache::{self, local_child},
};
use rusqlite::Connection;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs::File,
    io,
    path::Path,
};

// 重新安装后，旧任务仍能通过成功历史定位；未登记目录不属于任何清理操作。
// 只有仍登记的任务可能开始新会话；历史任务只检查既有目录。
const JOBS: &str = "WITH active(game_id,job_id) AS (
    SELECT game_id,job_id FROM game_installations WHERE ?1 IS NULL OR game_id=?1
    UNION SELECT game_id,job_id FROM game_directory_imports
        WHERE workspace_token IS NOT NULL AND (?1 IS NULL OR game_id=?1)
), jobs(game_id,job_id) AS (
    SELECT release_id,job_id FROM install_history WHERE kind='game' AND phase='complete'
        AND (?1 IS NULL OR release_id=?1)
    UNION SELECT game_id,job_id FROM active
) SELECT jobs.game_id, CAST(jobs.job_id AS TEXT),
    (SELECT enabled FROM migoto_global WHERE id=1) AND active.job_id IS NOT NULL AND
    CASE WHEN json_valid(p.profile) THEN coalesce(
        json_extract(p.profile,'$.launch.migotoEnabled')=1
        AND coalesce(json_extract(p.profile,'$.runtime.mode'),'proton')<>'native', 0)
    ELSE 0 END
FROM jobs LEFT JOIN active USING(game_id,job_id)
LEFT JOIN game_launch_profiles p ON p.game_id=jobs.game_id";

pub(crate) struct Cleanup {
    // 根和任务句柄固定删除边界；外部目录名与部署清单不提供删除授权。
    root: Option<File>,
    tasks: Vec<(String, File)>,
    leases: BTreeMap<String, File>,
}

// 符号链接、挂载或权限不符不是“未安装”，需要报错而不能静默越过。
fn absent(result: io::Result<File>) -> io::Result<Option<File>> {
    match result {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 仅下载过资源时也可能存在根目录；必须看到数字任务目录才有部署。
pub(super) fn status_root(data: &Path) -> io::Result<Option<File>> {
    let Some(data) = absent(open_existing(data))? else {
        return Ok(None);
    };
    absent(local_child(&data, "3DMigoto".as_ref()))
}

fn root() -> io::Result<Option<File>> {
    status_root(&UserDirs::current()?.data_dir())
}

#[derive(Deserialize)]
struct Record {
    // 收据只用于报告所选版本；即使旧收据携带任意路径，清理也不会读取它们。
    packages: Option<Versions>,
}

pub(super) fn status(root: Option<&File>, job: Option<&str>) -> io::Result<Option<Versions>> {
    let (Some(root), Some(job)) = (root, job) else {
        return Ok(None);
    };
    let Some(directory) = absent(local_child(root, job.as_ref()))? else {
        return Ok(None);
    };
    // 旧部署没有版本字段，损坏的收据也不能挡住用户取消部署。
    let record = task_cache::load::<Record>(&directory, "deployment.json".as_ref());
    let versions = match record {
        Ok(record) => record.and_then(|record| record.packages).unwrap_or_default(),
        Err(error) if matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => Versions::default(),
        Err(error) => return Err(error),
    };
    Ok(Some(versions))
}

fn prune_task(root: &File, job: &str, directory: &File) -> io::Result<()> {
    // 只删导入器树下的链接条目，不进入 Game/<任务号> 或所选源包。
    clear_directory(directory)?;
    remove_held_dir(root, job, directory)
}

// 显式撤销由调用者持有当前游戏的租约，不扫描该游戏的历史任务。
pub(super) fn undeploy(data: &Path, job: &str) -> io::Result<()> {
    let Some(root) = status_root(data)? else {
        return Ok(());
    };
    let Some(directory) = absent(local_child(&root, job.as_ref()))? else {
        return Ok(());
    };
    prune_task(&root, job, &directory)?;
    root.sync_all()
}

impl Cleanup {
    /// 调用者持有 SQLite 写事务，直到提交前都不能新启用全局或游戏开关。
    pub(crate) fn plan(db: &Connection, game: Option<&str>) -> io::Result<Self> {
        let mut select = db.prepare(JOBS).map_err(io::Error::other)?;
        let mut rows = select.query([game]).map_err(io::Error::other)?;
        let mut cleanup = Self { root: None, tasks: Vec::new(), leases: BTreeMap::new() };
        // 没有安装历史时不探测磁盘；同一游戏的历史任务只拿一次租约。
        if let Some(first) = rows.next().map_err(io::Error::other)? {
            cleanup.root = root()?;
            cleanup.add(first.try_into().map_err(io::Error::other)?)?;
            while let Some(row) = rows.next().map_err(io::Error::other)? {
                cleanup.add(row.try_into().map_err(io::Error::other)?)?;
            }
        }
        Ok(cleanup)
    }

    fn lock(&mut self, game: String) -> io::Result<()> {
        if let Entry::Vacant(lock) = self.leases.entry(game) {
            let lease = guard::game(lock.key())?;
            lock.insert(lease);
        }
        Ok(())
    }

    fn add(&mut self, (game, job, armed): (String, String, bool)) -> io::Result<()> {
        // 游戏可能正在发布首个部署目录；先锁住有启动资格的游戏，再观察磁盘。
        let unlocked = if armed {
            self.lock(game)?;
            if self.root.is_none() {
                self.root = root()?;
            }
            None
        } else {
            Some(game)
        };
        let directory = self.root.as_ref().map(|root| absent(local_child(root, job.as_ref()))).transpose()?.flatten();
        if let Some(directory) = directory {
            if let Some(game) = unlocked {
                self.lock(game)?;
            }
            self.tasks.push((job, directory));
        }
        Ok(())
    }

    pub(crate) fn prune(&self) -> io::Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        for (job, directory) in &self.tasks {
            prune_task(root, job, directory)?;
        }
        // 目录项删除同步成功后，上层才能提交关闭状态。
        root.sync_all()
    }
}
