//! 先证明安装位置和收据身份，再从认证清单与磁盘正文推断发布版本。

mod releases;
pub(super) use releases::release;

use super::{Installed, registry, stale};
use crate::server::{
    database::first_column,
    filesystem::UserDirs,
    game_install::{deploy, manifest::Plan, rules::Applied, uninstall},
    metadata::installs::disk_identity,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{fs::File, io, path::Path};

// 句柄按根、正文和收据分开固定，不能用正文同名目录重建收据。
pub(super) struct Site {
    root: File,
    pub(super) body: File,
    identity: [[u64; 4]; 3],
}

impl Site {
    pub(super) fn open(db: &Connection, row: &Installed) -> io::Result<Self> {
        require_registration(db, row)?;
        let (root, body, receipt) = uninstall::verified_repair_body(&UserDirs::current()?.data_dir(), db, row).map_err(explain_evidence)?;
        // 目录和收据都须是预览固定的对象，光靠登记路径或卷名不足以授权。
        let identity = [disk_identity(&root)?, disk_identity(&body)?, disk_identity(&receipt)?];
        Ok(Self { root, body, identity })
    }

    fn overlay(&self, row: &Installed) -> io::Result<Option<Applied>> {
        // 路径被规则覆盖前先验证规则实际落盘，缓存声明本身不能豁免正文。
        let state = Applied::load(&self.root, row)?;
        if let Some(state) = &state {
            state.verify(&self.body)?;
        }
        Ok(state)
    }
}

fn require_registration(db: &Connection, row: &Installed) -> io::Result<()> {
    if registry::lookup(db, &row.game_id)?.as_ref() != Some(row) || !registry::installation_completed(db, row.job_id, &row.game_id)? {
        return Err(stale());
    }
    // 卸载中即使仍有原目录，也不再属于可以继续写入的安装。
    let removing: bool =
        db.query_row("SELECT EXISTS(SELECT 1 FROM game_removals WHERE job_id=?1)", [row.job_id], first_column).map_err(io::Error::other)?;
    if removing {
        return Err(stale());
    }
    Ok(())
}

fn explain_evidence(error: io::Error) -> io::Error {
    // 仅翻译受支持的证据错误；原始 I/O 故障用于判断能否按原计划重试。
    if !uninstall::is_evidence_error(&error) {
        return error;
    }
    let message = match error.to_string().as_str() {
        uninstall::VOLUME => "无法核对原安装卷，请接回原数据盘后检查",
        uninstall::DIRECTORY => "原安装目录不可用或已变化，请恢复原目录后检查",
        uninstall::RECEIPT => "原安装收据无法核对，请先处理安装登记问题",
        _ => return error,
    };
    io::Error::new(error.kind(), message)
}

// 资源修订、正文目录身份和规则状态都保持原值，才能消耗同一确认令牌。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proof {
    site: [[u64; 4]; 3],
    pub(super) revision: String,
    overlay_stamp: Option<String>,
}

impl Proof {
    pub(super) fn open(&self, db: &Connection, row: &Installed) -> io::Result<Site> {
        let site = Site::open(db, row)?;
        // 重开用的是当前登记，磁盘身份必须与冻结值完全相同。
        if site.identity != self.site {
            return Err(stale());
        }
        Ok(site)
    }

    // 重新打开后也核对规则版本，不能用另一代屏蔽规则接受新的缺件。
    pub(super) fn overlay(&self, site: &Site, row: &Installed) -> io::Result<Option<Applied>> {
        let overlay = site.overlay(row)?;
        if overlay.as_ref().map(Applied::repair_stamp).transpose()? != self.overlay_stamp {
            return Err(stale());
        }
        Ok(overlay)
    }
}

fn insufficient(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

#[derive(Debug, thiserror::Error)]
#[error("此次安装只证明发行商启动器或安装程序；请在官方启动器中检查游戏本体")]
pub(super) struct PublisherOnly;

fn original(db: &Connection, row: &Installed, root: &File) -> io::Result<Plan> {
    let sql = "SELECT plan_path,plan_bytes IS NOT NULL,plan_sha256=?2 AND stage_name IS NULL FROM game_installed_metadata WHERE job_id=?1";
    let registration: Option<(Option<String>, bool, bool)> =
        db.query_row(sql, params![row.job_id, row.plan_sha256], |r| r.try_into()).optional().map_err(io::Error::other)?;
    let plan = read_original((db, root), row, registration)?;
    validate_original(row, &plan)?;
    Ok(plan)
}

fn read_original(
    (db, root): (&Connection, &File),
    row: &Installed,
    registration: Option<(Option<String>, bool, bool)>,
) -> io::Result<Plan> {
    // 有登记时不能回退到任务缓存：损坏或未完成的记录必须显式失败。
    let sha = &row.plan_sha256;
    match registration {
        Some((None, true, true)) => {
            // 小计划保存在 SQLite，仍用安装登记中的同一摘要核验原字节。
            let bytes = db.blob_open("main", "game_installed_metadata", "plan_bytes", row.job_id, true).map_err(io::Error::other)?;
            Plan::read_verified(bytes, sha)
        }
        Some((Some(path), false, true)) if path == "cache/plan.json" => Plan::read_verified(deploy::regular(root, Path::new(&path))?, sha),
        None => {
            // 旧登记没有新式元数据时，仅从原任务号对应的私有缓存读取。
            let data = UserDirs::current()?.open_data_dir()?;
            let cache = crate::server::task_cache::local_child(&data, "cache".as_ref())?;
            let task = crate::server::task_cache::local_child(&cache, row.job_id.to_string().as_ref())?;
            Plan::load(&task, sha)
        }
        // 不接受阶段文件、双来源或摘要不匹配的元数据记录。
        _ => Err(insufficient("原冻结计划缺失或未与安装收据匹配")),
    }
}

fn validate_original(row: &Installed, plan: &Plan) -> io::Result<()> {
    let matches = (&plan.game_id, &plan.folder, &plan.channel, &plan.quality, &plan.version)
        == (&row.game_id, &row.folder, &row.channel, &row.quality, &row.version);
    // 原安装也可能从专用 Prefix 入口启动；只接受冻结计划记录的那个入口。
    if !matches || (row.entry != plan.entry && row.prefix_entry().is_none_or(|path| plan.install.prefix_entry() != Some(path))) {
        return Err(insufficient("原冻结计划的游戏、渠道、画质、版本或入口不匹配"));
    }
    Ok(())
}
