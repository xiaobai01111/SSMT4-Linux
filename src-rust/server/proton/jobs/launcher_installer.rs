//! 安装包独立于游戏和 Prefix；本服务只负责下载，不启动安装程序。
//! 共享活动记录只保留身份；原生下载器管理传输，公共历史保留终态。
//! 迁移后用当前数据根定位文件，不从历史读取绝对路径或 URL。

use super::{Center, DownloadJob, Store, Subject};
use crate::server::{
    download::{DownloadManager, DownloadSpec, TaskId, TaskSnapshot, hash_span},
    filesystem::{LAUNCHER_INSTALLERS as DIRECTORY, UserDirs},
    game_install::{guard, manifest, prefix_launcher::validate_exe, registry, transfer::decode},
    resource_updater::game::{InstallSource, LauncherInstaller},
    task_cache,
};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::{
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const KIND: &str = "launcher_installer";

mod status;
use status::terminal;

#[derive(Deserialize, Serialize)]
struct Receipt {
    id: i64,
    release_id: String,
    filename: String,
    size: u64,
}

impl Receipt {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        serde_json::from_str(row.get_ref(0)?.as_str()?)
            .map_err(|error| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error)))
    }

    fn project(self, path: PathBuf, phase: &str) -> DownloadJob {
        let mut job =
            DownloadJob::new((self.id, Subject::LauncherInstaller(self.release_id)), phase.into(), (self.filename, Some(self.size)));
        job.destination_path = Some(path);
        job
    }
}

// 活动与历史都基于当前数据根重建路径，库中的文件名不能指定其他目录。
pub(super) fn destination(root: &Path, id: i64, filename: &str) -> io::Result<PathBuf> {
    if filename.contains('/') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "启动器安装包文件名必须是单个路径段"));
    }
    validate_exe(filename)?;
    Ok(root.with_file_name(DIRECTORY).join(id.to_string()).join(filename))
}

// 已完成的回执不能证明玩家没有移动或修改文件。
fn verified(job: &DownloadJob, dirs: &UserDirs, (size, digest): (u64, &[u8; 32])) -> io::Result<bool> {
    if job.total != Some(size) {
        return Ok(false);
    }
    let Some(file) = published_file(dirs, job.job_id, &job.name)? else { return Ok(false) };
    // 文件还是原长度且不可执行才值得复查整份摘要；同名替换不是完成证明。
    let meta = file.metadata()?;
    Ok((meta.len(), meta.permissions().mode() & 0o111) == (size, 0) && hash_span(&file, 0..size, &|| false)? == *digest)
}

// 只将不存在视为丢失；权限或归属检查失败不能被当成普通缓存未命中。
fn published_file(dirs: &UserDirs, id: i64, name: &str) -> io::Result<Option<std::fs::File>> {
    let data = dirs.open_data_dir()?;
    let open = || -> io::Result<_> {
        let root = task_cache::local_child(&data, DIRECTORY.as_ref())?;
        let parent = task_cache::local_child(&root, id.to_string().as_ref())?;
        task_cache::open_record(&parent, name.as_ref())
    };
    let opened = open();
    match opened {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result,
    }
}

struct Artifact {
    installer: LauncherInstaller,
    release: String,
    digest: [u8; 32],
}

impl Artifact {
    // 活动任务不能换用另一份大小；校验完成的文件时不持账本锁。
    fn reusable(&self, job: &DownloadJob, dirs: &UserDirs) -> io::Result<bool> {
        if job.phase == "complete" {
            return verified(job, dirs, (self.installer.size, &self.digest));
        }
        if job.total == Some(self.installer.size) {
            return Ok(true);
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "同一启动器安装包仍在下载，交付长度已变化"))
    }
}

impl Center<'_> {
    pub(in super::super) fn enqueue_launcher_installer(&self, game: &str, install: i64) -> io::Result<DownloadJob> {
        if !manifest::valid_id(game) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "无效的游戏标识"));
        }
        // 在线收据与当前交付包必须在同一安装代次下读取；操作锁阻止换代。
        let _installation = guard::game(game)?;
        let artifact = self.launcher_artifact(game, install)?;
        let dirs = UserDirs::current()?;
        // 在磁盘上复核已有正文时归还账本锁，避免阻塞其他项的状态读写。
        let existing = {
            let mut store = self.ledger()?;
            self.accepting()?;
            store.matching_launcher(self.manager, &artifact.release)?
        };
        if let Some(job) = existing
            && artifact.reusable(&job, &dirs)?
        {
            return Ok(job);
        }
        // 校验期间宿主可能关闭；只有仍接单时才能分配新的下载号。
        let mut store = self.ledger()?;
        self.accepting()?;
        store.submit_launcher(self.manager, &dirs, artifact)
    }

    fn launcher_artifact(&self, game: &str, install: i64) -> io::Result<Artifact> {
        let registered = registry::lookup(self.ledger()?.connection()?, game)?
            .filter(|row| row.job_id == install)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "启动器安装包所属的游戏安装已变化"))?;
        if !registered.online()? {
            return Err(io::Error::new(io::ErrorKind::NotFound, "启动器安装包所属的游戏安装不在线"));
        }
        // 不从渲染器接收渠道或者网络地址，也不从离线登记猜测来源。
        let installer = InstallSource::for_game(game)?.prefix_launcher_installer(&registered.channel)?;
        let digest = decode(&installer.sha256)?;
        let release = format!("{game}:{install}:{}", installer.sha256);
        Ok(Artifact { installer, release, digest })
    }
}

impl Store {
    fn find_launcher(&mut self, id: i64) -> io::Result<Option<Receipt>> {
        self.connection()?
            .query_row("SELECT record FROM download_tasks WHERE job_id=?1 AND kind=?2", params![id, KIND], Receipt::from_row)
            .optional()
            .map_err(io::Error::other)
    }

    fn matching_launcher(&mut self, manager: &DownloadManager, release: &str) -> io::Result<Option<DownloadJob>> {
        // 排除游戏行以使用共享下载表的发布标识索引。
        let sql = "SELECT record FROM download_tasks WHERE kind=?1 AND kind<>'game' AND json_extract(record,'$.release_id')=?2
            ORDER BY job_id DESC LIMIT 1";
        let row = self.connection()?.query_row(sql, params![KIND, release], Receipt::from_row).optional().map_err(io::Error::other)?;
        if let Some(row) = row {
            // 刚结算的完成项已写入公共历史，直接复用同一快照，不再读取一次。
            let job = self.update_launcher(manager, row)?;
            if !terminal(&job.phase) || job.phase == "complete" {
                return Ok(Some(job));
            }
        }
        self.completed_download(KIND, release)
    }

    fn submit_launcher(&mut self, manager: &DownloadManager, dirs: &UserDirs, artifact: Artifact) -> io::Result<DownloadJob> {
        let Artifact { installer, release, digest } = artifact;
        let id = self.allocate_launcher()?;
        let row = Receipt { id, release_id: release, filename: installer.filename, size: installer.size };
        let target = destination(&self.root, id, &row.filename)?;
        // 任务缓存与最终安装包分别固定，后者不占用游戏或 Prefix 的名称。
        let parent = task_cache::child(&dirs.open_data_dir()?, DIRECTORY.as_ref())?;
        let parent = task_cache::child(&parent, id.to_string().as_ref())?;
        // 公共回执必须能无损传递给只接受 UTF-8 路径的桌面桥。
        if target.to_str().is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "启动器安装包的保存位置不能表示为 UTF-8"));
        }
        let mut spec = DownloadSpec::new(installer.url, &target);
        // 只对固定入口发起 GET；签名跳转只留在当次请求内，不写 Range 布局或续传地址。
        spec.connections = Some(1);
        spec.expected_length = Some(installer.size);
        spec.sha256 = Some(digest);
        // 业务回执先落盘：即使传输很快完成，它也始终对应一个可查询的公共任务。
        self.insert_launcher(&row)?;
        match manager.submit_launcher_installer(spec, TaskId(id), &parent) {
            Ok(_) => self.project_launcher((row, target), manager.snapshot(TaskId(id))),
            Err(error) => self.fail_launcher(row.project(target, "failed"), error.to_string()),
        }
    }

    fn allocate_launcher(&mut self) -> io::Result<i64> {
        let root = self.root.clone();
        let db = self.connection()?;
        task_cache::allocate_after(&root, registry::database_floor(db)?, db)
    }

    fn insert_launcher(&mut self, row: &Receipt) -> io::Result<()> {
        let record = serde_json::to_string(row)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let nanos = i64::try_from(now).map_err(io::Error::other)?;
        let sql = "INSERT INTO download_tasks(job_id,kind,record,updated_ns) VALUES (?1,?2,?3,?4)";
        let inserted = self.connection()?.execute(sql, params![row.id, KIND, record, nanos]);
        inserted.map(|_| ()).map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests;
