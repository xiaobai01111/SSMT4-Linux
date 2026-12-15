//! 路径仅用于显示或定位；写入者须持有目录描述符并独占发布正式任务根。

use super::{manifest, registry};
use crate::server::{
    filesystem::{UserDirs, descriptor},
    task_cache,
};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub(crate) const MEDIA: &str = "游戏资源";
pub(crate) const PREFIX: &str = "Prefix";
pub(crate) const RECEIPT: &str = ".ssmt4-game.json";
// 正式安装、外部导入和 Mod 工作区使用相同的任务容器。
pub(crate) const TASK_DIRECTORY: &str = "Game";

pub(crate) fn task_path(data: &Path, task: &str) -> PathBuf {
    data.join(TASK_DIRECTORY).join(task)
}

#[derive(serde::Serialize)]
pub(crate) struct Paths {
    #[serde(rename = "gameDir")]
    pub game: PathBuf,
    pub prefix: PathBuf,
}

// 清单解析与登记重开使用同一条规则，不因来源目录已离线而放宽。
pub(crate) use manifest::validate_folder as check_folder;

pub(crate) fn paths(job_id: i64, folder: &str) -> io::Result<Paths> {
    check_folder(folder)?;
    if job_id <= 0 {
        return Err(io::Error::other("游戏任务编号必须为正数"));
    }
    let dirs = UserDirs::current()?;
    let id = job_id.to_string();
    let data = dirs.data_dir();
    let parent = task_path(&data, &id);
    Ok(Paths { game: parent.join(folder), prefix: parent.join(PREFIX) })
}

// Game 必须是本活动根中的真实私有目录，不允许通过链接或子挂载重定向。
pub(crate) fn game_root() -> io::Result<File> {
    task_cache::child(&UserDirs::current()?.open_data_dir()?, OsStr::new(TASK_DIRECTORY))
}

pub(crate) fn allocate(root: &std::path::Path, db: &rusqlite::Connection) -> io::Result<i64> {
    let mut floor = registry::database_floor(db)?;
    // 库重建且缓存清空后，仍避免复用磁盘上的编号；
    // 未知目录和链接一律不碰。
    for item in fs::read_dir(descriptor(&game_root()?))? {
        let name = item?.file_name();
        if let Some(id) = name.to_str().and_then(|n| n.parse::<i64>().ok()) {
            floor = floor.max(id);
        }
    }
    task_cache::allocate_after(root, floor, db)
}
