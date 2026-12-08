//! 安装登记只定位候选；撤销权限来自部署发布时签发的独立凭据。

use super::{deploy::Versions, dx12_deployment, ownership};
use crate::server::{
    filesystem::{UserDirs, open_existing},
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
    rc::Rc,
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

struct Slot {
    parent: Rc<File>,
    name: String,
    directory: Option<File>,
}

impl Slot {
    fn retire(&self) -> io::Result<()> {
        ownership::retire(&self.parent, &self.name, self.directory.as_ref())
    }

    fn present(&self) -> io::Result<bool> {
        // 仍有隔离态也不是成功，即使正式名字已经不可见。
        Ok(open_slot(&self.parent, &self.name)?.is_some() || ownership::pending(&self.parent, &self.name)?)
    }
}

pub(crate) struct Cleanup {
    root: Option<Rc<File>>,
    dx12: Option<Rc<File>>,
    slots: Vec<Slot>,
    leases: BTreeMap<String, File>,
}

// 符号链接、挂载或权限不符不是“未安装”，需要报错而不能静默越过。
pub(super) fn absent(result: io::Result<File>) -> io::Result<Option<File>> {
    match result {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 仅下载过资源时也可能存在根目录；必须看到数字任务目录才有部署。
pub(super) fn status_root(data: &Path) -> io::Result<Option<File>> {
    // 数据根不可访问不能证明未部署，只有已打开根下缺少 3DMigoto 才是空状态。
    let data = open_existing(data)?;
    absent(local_child(&data, "3DMigoto".as_ref()))
}

pub(crate) fn require_dx11(data: &Path, task: &str) -> io::Result<()> {
    if let Some(root) = status_root(data)?
        && absent(local_child(&root, task.as_ref()))?.is_some()
    {
        return Ok(());
    }
    Err(super::invalid("请先在 3DMigoto 管理中部署当前游戏的 DX11 资源。"))
}

fn root() -> io::Result<Option<File>> {
    let data = UserDirs::current()?.open_data_dir()?;
    absent(local_child(&data, "3DMigoto".as_ref()))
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
        // 崩溃后只有隔离目录时也应允许再次撤销。
        return Ok(ownership::pending(root, job)?.then(Versions::default));
    };
    // 旧部署仍可查看；回执可读与否都不在状态查询中授予删除权。
    let record = task_cache::load::<Record>(&directory, "deployment.json".as_ref());
    let versions = match record {
        Ok(record) => record.and_then(|record| record.packages).unwrap_or_default(),
        Err(error) if matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => Versions::default(),
        Err(error) => return Err(error),
    };
    Ok(Some(versions))
}

pub(super) fn kept() -> io::Error {
    io::Error::other(crate::UiIssue::new("MIGOTO_DEPLOYMENT_KEPT", "无法确认部署文件归属或内容已改变，已保留文件。"))
}

pub(super) fn partial() -> io::Error {
    io::Error::other(crate::UiIssue::new("MIGOTO_CLEANUP_PARTIAL", "部署清理未完全确认，请重新读取设置和部署状态。"))
}

fn open_slot(parent: &File, name: &str) -> io::Result<Option<File>> {
    absent(local_child(parent, name.as_ref())).map_err(|_| kept())
}

pub(super) fn remove_slot(parent: &File, name: &str) -> io::Result<()> {
    let live = open_slot(parent, name)?;
    ownership::retire(parent, name, live.as_ref())
}

// 显式撤销由调用者持有当前游戏的租约，不扫描该游戏的历史任务。
pub(super) fn undeploy(data: &Path, job: &str) -> io::Result<()> {
    let data = task_cache::open_business_path(data)?;
    let Some(root) = absent(local_child(&data, "3DMigoto".as_ref())).map_err(|_| kept())? else {
        return Ok(());
    };
    remove_slot(&root, job)
}

impl Cleanup {
    /// 调用者持有 SQLite 写事务，直到提交前都不能新启用全局或游戏开关。
    pub(crate) fn plan(db: &Connection, game: Option<&str>) -> io::Result<Self> {
        let mut select = db.prepare(JOBS).map_err(io::Error::other)?;
        let mut rows = select.query([game]).map_err(io::Error::other)?;
        let mut cleanup = Self { root: None, dx12: None, slots: Vec::new(), leases: BTreeMap::new() };
        // 没有安装历史时不探测磁盘；同一游戏的历史任务只拿一次租约。
        let Some(first) = rows.next().map_err(io::Error::other)? else { return Ok(cleanup) };
        cleanup.open_roots()?;
        cleanup.add(first.try_into().map_err(io::Error::other)?)?;
        while let Some(row) = rows.next().map_err(io::Error::other)? {
            cleanup.add(row.try_into().map_err(io::Error::other)?)?;
        }
        // 所有游戏先取得租约，再核对整批；不能删完前一个才发现后一个没有授权。
        for slot in &cleanup.slots {
            if !ownership::verify(&slot.parent, &slot.name, slot.directory.as_ref())? {
                return Err(kept());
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

    fn open_roots(&mut self) -> io::Result<()> {
        let root = root().map_err(|_| kept())?;
        self.dx12 = dx12_deployment::root(root.as_ref()).map_err(|_| kept())?.map(Rc::new);
        self.root = root.map(Rc::new);
        Ok(())
    }

    fn add(&mut self, (game, job, armed): (String, String, bool)) -> io::Result<()> {
        // 游戏可能正在发布首个部署目录；先锁住有启动资格的游戏，再观察磁盘。
        let unlocked = if armed {
            self.lock(game)?;
            if self.root.is_none() {
                // 首次查看时尚未创建根，拿到租约后再看已有会话是否刚发布。
                self.open_roots()?;
            }
            None
        } else {
            Some(game)
        };
        let previous = self.slots.len();
        if let Some(root) = &self.root {
            collect(&mut self.slots, root, &job)?;
        }
        self.collect_dx12(&job)?;
        if self.slots.len() != previous
            && let Some(game) = unlocked
        {
            self.lock(game)?;
        }
        Ok(())
    }

    fn collect_dx12(&mut self, job: &str) -> io::Result<()> {
        let Some(root) = &self.dx12 else { return Ok(()) };
        let Some(parent) = open_slot(root, job)?.map(Rc::new) else { return Ok(()) };
        // 任务目录只是容器；未知模式、手动文件不属于任何已发布模式。
        for mode in dx12_deployment::Mode::DX12 {
            collect(&mut self.slots, &parent, mode.folder())?;
        }
        Ok(())
    }

    pub(crate) fn prune(&self) -> io::Result<()> {
        let Some((first, rest)) = self.slots.split_first() else { return Ok(()) };
        first.retire()?;
        // 从第二项起，失败不能掩盖此前已成功修改的目录。
        for slot in rest {
            slot.retire().map_err(|_| partial())?;
        }
        self.confirm_pruned()
    }

    fn confirm_pruned(&self) -> io::Result<()> {
        // 某个先处理的名字可能在清理后续目标时重新出现；不对外声称仍然为空。
        for slot in &self.slots {
            if slot.present().map_err(|_| partial())? {
                return Err(partial());
            }
        }
        Ok(())
    }

    // 文件系统清理不能随 SQLite 回滚；提交或回执失败不能当成一次未执行的保存。
    pub(crate) fn after_prune(cleanup: Option<&Self>, result: io::Result<()>) -> io::Result<()> {
        if cleanup.is_some_and(|work| !work.slots.is_empty()) { result.map_err(|_| partial()) } else { result }
    }
}

fn collect(slots: &mut Vec<Slot>, parent: &Rc<File>, name: &str) -> io::Result<()> {
    let live = open_slot(parent, name)?;
    if live.is_some() || ownership::pending(parent, name)? {
        slots.push(Slot { parent: Rc::clone(parent), name: name.into(), directory: live });
    }
    Ok(())
}
