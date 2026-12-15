//! 设置页只检查活动导入器对应的资源目录，不解析资产或迁移旧工作区。

use super::{
    MigotoMode, ModWorkspace, Roots, WorkspaceTarget, invalid, read_request,
    registration::{registered_workspace_with, require_workspace, task_directory},
};
use crate::server::migoto::Protocol;
use crate::server::{
    database::Database,
    filesystem::{UserDirs, descriptor, locations, mount_id, open_existing},
    game_install::{guard, layout::task_path},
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

// 渲染进程只传递工作区标识，目录始终从受管任务推导。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target<T = ModWorkspace> {
    game: String,
    task: String,
    workspace: T,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Open { path: String },
    Inspect { path: String, exists: bool, entries: Vec<String> },
}

fn target(data: &Path, open: bool, request: Target<WorkspaceTarget>) -> io::Result<(Target, Option<MigotoMode>)> {
    // 旧资源接口只为原生库开放目录入口，不能向它发起通用包检查。
    let Target { game, task, workspace } = request;
    match workspace {
        WorkspaceTarget::Common(workspace) => {
            require_workspace(data, &game, workspace)?;
            Ok((Target { game, task, workspace }, None))
        }
        WorkspaceTarget::Loader(mode) if open && mode.protocol() == Protocol::Native => {
            Ok((Target { game, task, workspace: mode.workspace() }, Some(mode)))
        }
        _ => Err(invalid("未知的 Mod 工作区。")),
    }
}

pub(in crate::server::migoto) fn run(open: bool, input: impl Read, out: impl Write) -> io::Result<()> {
    let request: Target<WorkspaceTarget> = read_request(input)?;
    let dirs = UserDirs::current()?;
    let data = dirs.data_dir();
    let (target, native) = target(&data, open, request)?;
    // 两个动作均不迁移数据库；只有能创建资源叶的命令需要写入授权。
    let _lease = open.then(locations::writer_session).transpose()?;
    let config = if open { dirs.open_config_root()? } else { open_existing(&dirs.config_dir())? };
    let db = Database::open_read_only_in(&config).map_err(io::Error::other)?;
    let db = db.read_connection().map_err(io::Error::other)?;
    let workspace = Workspace::resolve(db, &data, &target)?;
    // 原生模式与列表共用游戏能力和库路径解析，确保文件管理器打开的就是当前库。
    if let Some(mode) = native {
        let path = super::overtone::open(&data, (&target.game, &target.task, mode), &workspace.task)?;
        return serde_json::to_writer(out, &Reply::Open { path }).map_err(io::Error::from);
    }
    // 先验证展示路径能传到桌面，避免显式打开已创建目录却无法返回回执。
    let path = task_path(&data, &target.task).join(&target.workspace.layout()?.mods);
    let path = path.into_os_string().into_string().map_err(|path| invalid(format!("Mod 资源路径不是 UTF-8：{path:?}")))?;
    let reply = if open {
        workspace.open_folder(db)?;
        Reply::Open { path }
    } else {
        workspace.inspect(path)?
    };
    serde_json::to_writer(out, &reply).map_err(io::Error::from)
}

struct Workspace<'a> {
    data: &'a Path,
    target: &'a Target,
    task: File,
}

impl<'a> Workspace<'a> {
    fn resolve(db: &Connection, data: &'a Path, target: &'a Target) -> io::Result<Self> {
        let task = registered_workspace_with(db, (data, (&target.game, &target.task)))?
            .ok_or_else(|| invalid("游戏任务已变化，请刷新 Mod 页面。"))?;
        Ok(Self { data, target, task })
    }

    fn root(&self) -> io::Result<Option<File>> {
        self.target.workspace.layout()?.active(&self.task, false)
    }

    fn open_folder(&self, db: &Connection) -> io::Result<()> {
        // 打开已有目录不检查包，允许用户在文件管理器修复检查未通过的条目。
        if let Some(root) = self.root()? {
            return self.verify(Some(&root));
        }
        // 只有创建才拿写租约；拿锁后重新核对任务和实际目录。
        let _lease = guard::game(&self.target.game)?;
        let current = Self::resolve(db, self.data, self.target)?;
        same_directory(&self.task, &current.task)?;
        let root = match current.root()? {
            Some(root) => root,
            None => Roots::resolve(&current.task, self.target.workspace, true)?.active.ok_or_else(|| invalid("Mod 工作区尚未准备。"))?,
        };
        self.verify(Some(&root))
    }

    fn inspect(&self, path: String) -> io::Result<Reply> {
        // 只有资源叶缺失才回报不存在，任务或树本身的错误必须交给用户。
        let root = self.root()?;
        let mut entries = Vec::new();
        if let Some(root) = &root {
            // 仅跳过当前工作区已登记的禁用仓，不能跳过其他目录下的同名项。
            let disabled = self.target.workspace.layout()?.names()?.disabled;
            scan(root, Some((disabled, &mut entries)))?;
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
            let current_root =
                self.target.workspace.layout()?.active(&current_task, false)?.ok_or_else(|| invalid("Mod 资源目录已移动。"))?;
            same_directory(root, &current_root)?;
        }
        Ok(())
    }
}

pub(super) fn same_directory(expected: &File, current: &File) -> io::Result<()> {
    // 设备和 inode 一样也可能指向同卷绑定挂载；交付路径时同时校验挂载身份。
    let a = expected.metadata()?;
    let b = current.metadata()?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) || mount_id(expected)? != mount_id(current)? {
        return Err(invalid("Mod 资源目录已移动或替换，请刷新后重试。"));
    }
    Ok(())
}

// 隐藏名称只影响清单展示。除了单独核对的禁用仓，隐藏项仍须通过目录检查。
fn visible(name: &OsStr) -> bool {
    !name.as_encoded_bytes().starts_with(b".") && !name.to_string_lossy().to_ascii_lowercase().ends_with(super::SUFFIX)
}

fn scan(root: &File, listing: Option<(&str, &mut Vec<String>)>) -> io::Result<()> {
    let (disabled, mut entries) = listing.unzip();
    let disabled = disabled.map(OsStr::new);
    for item in fs::read_dir(descriptor(root))? {
        let name = item?.file_name();
        // 不遍历隐藏的禁用仓，仍须验证入口本身是本地真实目录。
        if disabled == Some(name.as_os_str()) {
            crate::server::task_cache::local_child(root, &name)?;
            continue;
        }
        inspect_entry(root, &name)?;
        // 子目录只验证内容，管理页仅接收第一层条目。
        let Some(entries) = entries.as_deref_mut().filter(|_| visible(&name)) else { continue };
        entries.push(name.into_string().map_err(|name| invalid(format!("Mod 资源名称不是 UTF-8：{name:?}")))?);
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
