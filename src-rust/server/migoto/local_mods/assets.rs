//! 设置页只检查活动导入器对应的资源目录，不解析资产或迁移旧工作区。

use super::super::importers;
use super::{
    ACTIVE, DX12, LEGACY, invalid, optional, read_request,
    registration::{registered_workspace_with, task_directory},
};
use crate::server::{
    database::Database,
    filesystem::{UserDirs, descriptor, locations, mount_id, open_existing},
    game_install::guard,
    task_cache,
};
use rusqlite::Connection;
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

#[cfg(test)]
mod tests;

// 模式来自命令名，目录来自活动清单；渲染进程不能指定任何路径。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    game: String,
    task: String,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Open { path: String },
    Inspect { path: String, exists: bool, entries: Vec<String> },
}

pub(in crate::server::migoto) fn run(open: bool, input: impl Read, out: impl Write) -> io::Result<()> {
    let target: Target = read_request(input)?;
    let dirs = UserDirs::current()?;
    let data = dirs.data_dir();
    let leaf = asset_leaf(&data, &target.game)?;
    // 两个动作均不迁移数据库；只有能创建资源叶的命令需要写入授权。
    let _lease = open.then(locations::writer_session).transpose()?;
    let config = if open { dirs.open_config_root()? } else { open_existing(&dirs.config_dir())? };
    let db = Database::open_read_only_in(&config).map_err(io::Error::other)?;
    let db = db.read_connection().map_err(io::Error::other)?;
    let workspace = Workspace::resolve(db, (&data, &target), leaf)?;
    // 先验证展示路径能传到桌面，避免显式打开已创建目录却无法返回回执。
    let path = data.join("Game").join(&target.task).join(leaf);
    let path = path.into_os_string().into_string().map_err(|path| invalid(format!("Mod 资源路径不是 UTF-8：{path:?}")))?;
    let reply = if open {
        workspace.open_folder(db)?;
        Reply::Open { path }
    } else {
        workspace.inspect(path)?
    };
    serde_json::to_writer(out, &reply).map_err(io::Error::from)
}

fn asset_leaf(data: &Path, game: &str) -> io::Result<&'static str> {
    // 只看活动游戏映射，不查询导入器开关、选项或已下载的软件包。
    let importer = importers(data)?.into_iter().find(|entry| entry.game_id == game);
    match importer {
        Some(importer) if importer.dx12.is_some() => Ok(DX12),
        Some(importer) if importer.id == "wwmi" => Ok(ACTIVE),
        _ => Err(invalid("此游戏没有受支持的 3DMigoto 资源目录。")),
    }
}

struct Workspace<'a> {
    data: &'a Path,
    target: &'a Target,
    task: File,
    leaf: &'static str,
}

impl<'a> Workspace<'a> {
    fn resolve(db: &Connection, (data, target): (&'a Path, &'a Target), leaf: &'static str) -> io::Result<Self> {
        // 原版还会检查旧 Mods 名，专用 DX12 资源页只接触 ModDX12。
        let leaves: &[_] = if leaf == ACTIVE { &[ACTIVE, LEGACY] } else { std::slice::from_ref(&leaf) };
        let task = registered_workspace_with(db, (data, (&target.game, &target.task)), leaves)?
            .ok_or_else(|| invalid("游戏任务已变化，请刷新 Mod 页面。"))?;
        Ok(Self { data, target, task, leaf })
    }

    fn root(&self) -> io::Result<Option<File>> {
        // WWMI 不借用或迁移旧名；两种根并存也必须走原有的整理流程。
        if self.leaf == ACTIVE && optional(task_cache::local_child(&self.task, LEGACY.as_ref()))?.is_some() {
            let issue = crate::UiIssue::new("MOD_ASSETS_LEGACY_CONFLICT", "发现旧 Mods 目录，请先在常规 Mod 管理中处理旧目录。");
            return Err(io::Error::new(io::ErrorKind::InvalidData, issue));
        }
        optional(task_cache::local_child(&self.task, self.leaf.as_ref()))
    }

    fn open_folder(&self, db: &Connection) -> io::Result<()> {
        // 打开已有目录不检查包，允许用户在文件管理器修复检查未通过的条目。
        if let Some(root) = self.root()? {
            return self.verify(Some(&root));
        }
        // 只有创建才拿写租约；拿锁后重新核对任务和旧目录冲突。
        let _lease = guard::game(&self.target.game)?;
        let current = Self::resolve(db, (self.data, self.target), self.leaf)?;
        same_directory(&self.task, &current.task)?;
        let root = match current.root()? {
            Some(root) => root,
            None => task_cache::child(&current.task, self.leaf.as_ref())?,
        };
        self.verify(Some(&root))
    }

    fn inspect(&self, path: String) -> io::Result<Reply> {
        // 只有资源叶缺失才回报不存在，任务或树本身的错误必须交给用户。
        let root = self.root()?;
        let mut entries = Vec::new();
        if let Some(root) = &root {
            scan(root, Some(&mut entries))?;
        }
        self.verify(root.as_ref())?;
        entries.sort_unstable();
        Ok(Reply::Inspect { path, exists: root.is_some(), entries })
    }

    fn verify(&self, root: Option<&File>) -> io::Result<()> {
        // 绝对路径给文件管理器使用，交付前必须能从活动根重新定位到同一个任务和资源目录。
        let current_task = task_directory(self.data, &self.target.task)?;
        same_directory(&self.task, &current_task)?;
        if let Some(root) = root {
            let current_root = task_cache::local_child(&current_task, self.leaf.as_ref())?;
            same_directory(root, &current_root)?;
        }
        Ok(())
    }
}

fn same_directory(expected: &File, current: &File) -> io::Result<()> {
    // 设备和 inode 一样也可能指向同卷绑定挂载；交付路径时同时校验挂载身份。
    let a = expected.metadata()?;
    let b = current.metadata()?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) || mount_id(expected)? != mount_id(current)? {
        return Err(invalid("Mod 资源目录已移动或替换，请刷新后重试。"));
    }
    Ok(())
}

fn scan(root: &File, mut entries: Option<&mut Vec<String>>) -> io::Result<()> {
    for item in fs::read_dir(descriptor(root))? {
        let name = item?.file_name();
        inspect_entry(root, &name)?;
        // 隐藏项不展示，但其中的链接或挂载也会使目录未通过检查。
        if let Some(entries) = entries.as_deref_mut().filter(|_| !name.as_encoded_bytes().starts_with(b".")) {
            entries.push(name.into_string().map_err(|name| invalid(format!("Mod 资源名称不是 UTF-8：{name:?}")))?);
        }
    }
    Ok(())
}

fn inspect_entry(root: &File, name: &OsStr) -> io::Result<()> {
    // 核心策略同时挡住同设备绑定挂载；O_PATH 不会读取文件正文或打开设备。
    let policy = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    let entry = openat2(root, name, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), policy)
        .map_err(|error| io::Error::new(io::Error::from(error).kind(), format!("无法访问 Mod 资源 {name:?}：{error}")))?;
    let entry = File::from(entry);
    let metadata = entry.metadata()?;
    if metadata.is_dir() {
        return scan(&entry, None);
    }
    // 普通文件若有其他硬链接，不能证明内容只属于所选资源树。
    if metadata.is_file() && metadata.nlink() == 1 {
        return Ok(());
    }
    Err(invalid(format!("Mod 资源 {name:?} 不是独立的普通文件或目录。")))
}
