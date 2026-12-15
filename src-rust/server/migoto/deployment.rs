//! 安装登记只定位候选；撤销权限来自部署发布时签发的独立凭据。

use super::{ImporterStatus, MigotoMode, artifacts::storage, deploy::Versions, dx12_deployment, ownership};
use crate::server::migoto::Protocol;
use crate::server::{
    filesystem::{UserDirs, open_existing},
    game_install::guard,
    game_launch::profile::RuntimeMode,
    task_cache::{self, local_child},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet, btree_map::Entry},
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
    CASE WHEN json_valid(p.profile) THEN coalesce(json_extract(p.profile,'$.launch.migotoEnabled')=1, 0)
    ELSE 0 END,
    CASE WHEN json_valid(p.profile) THEN p.profile -> '$.runtime.mode' ELSE NULL END
FROM jobs LEFT JOIN active USING(game_id,job_id)
LEFT JOIN game_launch_profiles p ON p.game_id=jobs.game_id";

fn job(row: &rusqlite::Row<'_>) -> io::Result<(String, String, bool)> {
    let (game, task, enabled, mode): (String, String, bool, Option<String>) = row.try_into().map_err(io::Error::other)?;
    Ok((game, task, enabled && profile_mode(mode)? == RuntimeMode::Proton))
}

// 旧配置可以没有运行方式字段。运行协议与启动流程使用同一个档案解析器。
fn profile_mode(text: Option<String>) -> io::Result<RuntimeMode> {
    let mode = text.as_deref().map(serde_json::from_str::<serde_json::Value>).transpose()?;
    let profile = mode.map_or(serde_json::Value::Null, |value| serde_json::json!({"runtime":{"mode":value}}));
    Ok(RuntimeMode::from_profile(&profile))
}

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

    fn confirm_retired(&self) -> io::Result<()> {
        match self.present() {
            Ok(false) => Ok(()),
            Ok(true) | Err(_) => Err(partial()),
        }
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
    local_root(&data)
}

// 缺失的目录可以返回空状态。随包布局错误直接传回调用方。
pub(super) fn local_root(data: &File) -> io::Result<Option<File>> {
    absent(local_child(data, storage()?.root.as_ref()))
}

pub(super) fn require_dx11(data: &Path, task: &str) -> io::Result<File> {
    if let Some(root) = status_root(data)?
        && let Some(directory) = absent(local_child(&root, task.as_ref()))?
    {
        return Ok(directory);
    }
    Err(super::invalid("请先在「Mod 功能管理」的「XXMI 管理」中部署当前游戏的 DX11 资源。"))
}

fn root() -> io::Result<Option<File>> {
    let data = UserDirs::current()?.open_data_dir()?;
    local_root(&data)
}

#[derive(Deserialize)]
struct Record {
    // 收据只用于报告所选版本；即使旧收据携带任意路径，清理也不会读取它们。
    packages: Option<Versions>,
    #[serde(rename = "importerId")]
    importer: Option<String>,
    loader: Option<String>,
}

struct DirectSlot {
    mode: MigotoMode,
    versions: Versions,
    stale: bool,
}

fn direct_mode(id: Option<String>) -> io::Result<(MigotoMode, bool)> {
    let Some(id) = id else { return Ok((super::registry::legacy_importer()?, false)) };
    let mode = MigotoMode::try_from(id).ok().filter(|mode| mode.protocol() == Protocol::Importer);
    // 资源中撤销的模式仍可透过旧撤销入口处理，但状态标为过期。
    let Some(mode) = mode else { return Ok((super::registry::legacy_importer()?, true)) };
    Ok((mode, false))
}

fn direct_slot(directory: &File, importer: Option<&str>) -> io::Result<DirectSlot> {
    // 回执可读与否不授予删除权。旧条目仍可通过历史入口查看及撤销。
    let record = task_cache::load::<Record>(directory, storage()?.deployment_receipt.as_ref());
    match record {
        Ok(Some(record)) => {
            let (mode, unknown) = direct_mode(record.loader)?;
            let inconsistent =
                importer.zip(record.importer).is_some_and(|(current, saved)| !saved.is_empty() && !saved.eq_ignore_ascii_case(current));
            Ok(DirectSlot { mode, versions: record.packages.unwrap_or_default(), stale: unknown || inconsistent })
        }
        Ok(None) => legacy_slot(false),
        Err(error) if matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => legacy_slot(true),
        Err(error) => Err(error),
    }
}

fn legacy_slot(stale: bool) -> io::Result<DirectSlot> {
    Ok(DirectSlot { mode: super::registry::legacy_importer()?, versions: Versions::default(), stale })
}

pub(super) fn status(root: Option<&File>, task: Option<&str>, importer: &str) -> io::Result<(Option<Versions>, Option<MigotoMode>, bool)> {
    let slot = root.zip(task).map(|(root, task)| direct_state(root, task, Some(importer))).transpose()?.flatten();
    Ok(slot.map_or((None, None, false), |slot| (Some(slot.versions), Some(slot.mode), slot.stale)))
}

// 活动部署与历史盘点都认同隔离槽，进程中断后仍可使用原入口撤销。
fn direct_state(root: &File, task: &str, importer: Option<&str>) -> io::Result<Option<DirectSlot>> {
    match absent(local_child(root, task.as_ref()))? {
        Some(directory) => direct_slot(&directory, importer).map(Some),
        None if ownership::pending(root, task)? => legacy_slot(true).map(Some),
        None => Ok(None),
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Retired {
    pub game_id: String,
    pub task_id: String,
    pub mode: MigotoMode,
}

impl Retired {
    pub(super) fn remove(&self, reply: &mut super::Snapshot) -> io::Result<File> {
        // 重新读取的状态必须仍是无活动映射的同一任务和模式。
        // 即使请求来自旧窗口，也不能撤销恢复映射后的新部署。
        if !reply.retired_deployments.contains(self) {
            return Err(super::invalid("旧部署记录已变化，请刷新后重试。"));
        }
        let lease = guard::game(&self.game_id)?;
        remove_deployment(&reply.data_dir, &self.task_id, self.mode)?;
        reply.retired_deployments.retain(|row| row != self);
        Ok(lease)
    }
}

// 与清理共用已登记和成功安装任务范围，不枚举磁盘上的无主目录。
pub(super) fn retired(db: &Connection, live: &[ImporterStatus], roots: (Option<&File>, Option<&File>)) -> io::Result<Vec<Retired>> {
    let (Some(root), dx12) = roots else { return Ok(Vec::new()) };
    // 任务号全局唯一。仍有活动映射的任务通过原入口展示，包括已失效的后端。
    let active: HashSet<_> = live.iter().filter_map(|row| row.task_id.as_deref()).collect();
    let mut select = db.prepare(JOBS).map_err(io::Error::other)?;
    let mut rows = select.query([rusqlite::types::Null]).map_err(io::Error::other)?;
    let mut retired = Vec::new();
    while let Some(row) = rows.next().map_err(io::Error::other)? {
        let game_id: String = row.get(0).map_err(io::Error::other)?;
        let task_id: String = row.get(1).map_err(io::Error::other)?;
        if active.contains(task_id.as_str()) {
            continue;
        }
        let modes = retired_modes((root, dx12), &task_id)?;
        retired.extend(modes.into_iter().map(|mode| Retired { game_id: game_id.clone(), task_id: task_id.clone(), mode }));
    }
    Ok(retired)
}

// 只盘点受支持的槽位。缺少归属证明时，实际撤销仍由 ownership 拒绝。
fn retired_modes((root, mounted): (&File, Option<&File>), task: &str) -> io::Result<Vec<MigotoMode>> {
    let mut modes = dx12_deployment::status(mounted, Some(task))?;
    modes.extend(direct_state(root, task, None)?.map(|slot| slot.mode));
    Ok(modes)
}

pub(super) fn kept() -> io::Error {
    io::Error::other(crate::UiIssue::new("MIGOTO_DEPLOYMENT_KEPT", "无法确认部署文件归属或内容已改变，已保留文件。"))
}

pub(super) fn partial() -> io::Error {
    io::Error::other(crate::UiIssue::new("MIGOTO_CLEANUP_PARTIAL", "部署清理未完全确认，请重新读取设置和部署状态。"))
}

pub(super) fn remove_deployment(data: &Path, task: &str, mode: MigotoMode) -> io::Result<()> {
    // 不要求游戏磁盘在线；只清理当前登记任务的所选模式。
    // 完成清理才更新回执中的部署状态；错误不会把尚在位的模式隐藏。
    if mode.protocol() == Protocol::Importer { undeploy(data, task) } else { dx12_deployment::undeploy(data, task, mode) }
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
    let root_name = &storage()?.root;
    let Some(root) = absent(local_child(&data, root_name.as_ref())).map_err(|_| kept())? else {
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
        cleanup.add(job(first)?)?;
        while let Some(row) = rows.next().map_err(io::Error::other)? {
            cleanup.add(job(row)?)?;
        }
        cleanup.verify_ownership()?;
        Ok(cleanup)
    }

    // 所有游戏先取得租约，再核对整批；不能删完前一个才发现后一个没有授权。
    fn verify_ownership(&self) -> io::Result<()> {
        for slot in &self.slots {
            if !ownership::verify(&slot.parent, &slot.name, slot.directory.as_ref())? {
                return Err(kept());
            }
        }
        Ok(())
    }

    fn lock(&mut self, game: String) -> io::Result<()> {
        if let Entry::Vacant(lock) = self.leases.entry(game) {
            let lease = guard::game(lock.key())?;
            lock.insert(lease);
        }
        Ok(())
    }

    fn open_roots(&mut self) -> io::Result<()> {
        // 隔离记录错误仍使用清理诊断；声明无效则必须保留资源错误。
        storage()?;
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
        for mode in MigotoMode::slotted()? {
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
        // 某个先处理的名字可能在清理后续目标时重新出现；不对外声称仍然为空。
        self.slots.iter().try_for_each(Slot::confirm_retired)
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
