//! 安装收据相对活动根定位；
//! 搬家后不依赖旧绝对路径，也不允许同名链接伪装成在线游戏。

use crate::server::{
    filesystem::UserDirs,
    game_install::{
        layout,
        manifest::{self, Plan},
    },
    task_cache,
};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use serde::{Deserialize, Serialize};
use std::{ffi::OsStr, fs::File, io, os::unix::fs::MetadataExt};

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Receipt<T> {
    pub job_id: i64,
    pub game_id: T,
    pub folder: T,
    pub channel: T,
    pub quality: T,
    pub version: T,
    pub entry: T,
    pub plan_sha256: T,
}

pub(crate) type Installed = Receipt<String>;

impl<'a> Receipt<&'a str> {
    // 直接借用冻结计划，不为序列化再次复制游戏名和长路径。
    pub(crate) fn from_plan(id: i64, plan: &'a Plan, sha: &'a str) -> Self {
        Self {
            job_id: id,
            game_id: &plan.game_id,
            folder: &plan.folder,
            channel: &plan.channel,
            quality: &plan.quality,
            version: &plan.version,
            entry: &plan.entry,
            plan_sha256: sha,
        }
    }
}

impl Installed {
    pub(crate) fn prefix_entry(&self) -> Option<&str> {
        self.entry.strip_prefix("C:/")
    }

    pub(crate) fn validate_entry(&self) -> io::Result<()> {
        match self.prefix_entry() {
            Some(path) => super::super::prefix_launcher::validate_exe(path),
            None => manifest::validate_path(&self.entry),
        }
    }

    // 登记必须与目标目录内的收据及入口文件同时匹配。
    fn check_disk(&self) -> io::Result<bool> {
        manifest::validate_folder(&self.folder)?;
        self.validate_entry()?;
        let data = UserDirs::current()?.open_data_dir()?;
        // 查询绝不创建丢失的 Game、游戏目录或 Prefix；空目录不是安装证明。
        let games = task_cache::local_child(&data, OsStr::new("Game"))?;
        let parent = task_cache::local_child(&games, self.job_id.to_string().as_ref())?;
        let receipt = task_cache::load::<Self>(&parent, layout::RECEIPT.as_ref())?;
        if receipt.as_ref() != Some(self) {
            return Ok(false);
        }
        let game = task_cache::local_child(&parent, self.folder.as_ref())?;
        let prefix = task_cache::local_child(&parent, layout::PREFIX.as_ref())?;
        let (dir, path) = match self.prefix_entry() {
            Some(path) => (task_cache::local_child(&prefix, "drive_c".as_ref())?, path),
            None => (game, self.entry.as_str()),
        };
        // O_PATH 不读整个游戏也不打开设备；
        // 普通文件与外部硬链接都要区分。
        let policy = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
        let fd = openat2(&dir, path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), policy)?;
        let meta = File::from(fd).metadata()?;
        Ok(meta.is_file() && meta.nlink() == 1)
    }

    pub(crate) fn online(&self) -> io::Result<bool> {
        // 没有磁盘目标不等于未登记，不能因为离线释放 game_id 再发起安装。
        match self.check_disk() {
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP | libc::EXDEV)) => Ok(false),
            result => result,
        }
    }
}
