//! 原生库独立于 WWMI 包管理。打开与部署都从已核对的安装任务句柄逐层解析。

mod catalog;
mod profile;

use super::{FolderImport, MigotoMode, assets::same_directory, invalid, optional, registered_workspace, registration::task_directory};
use crate::server::filesystem::{UserDirs, locations};
use crate::server::{
    game_install::{guard, layout::task_path},
    migoto::importers,
    task_cache,
};
use catalog::Catalog;
use profile::Profile;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::{fs::File, io, path::Path};

fn library_root(mode: MigotoMode) -> io::Result<&'static str> {
    mode.definition().native()?;
    let root = &mode.definition().library_root;
    mode.workspace().check_library_root(root)?;
    Ok(root)
}

// 移出的包留在同一任务的管理目录下，不进入运行库扫描的子目录。
fn base(task: &File, mode: MigotoMode, create: bool) -> io::Result<(File, &'static str)> {
    let (base, leaf) = library_root(mode)?.rsplit_once('/').ok_or_else(|| invalid("原生库缺少管理目录。"))?;
    let mut dir = task.try_clone()?;
    // 目录叶来自活动清单，渲染端无权传递文件系统路径。
    for name in base.split('/') {
        dir = if create { task_cache::child(&dir, name.as_ref())? } else { task_cache::local_child(&dir, name.as_ref())? };
    }
    Ok((dir, leaf))
}

// 引用的库名来自已经校验的游戏映射，不能用任意的嵌套路径。
fn directory(task: &File, (library, mode): (&str, MigotoMode), create: bool) -> io::Result<File> {
    let (mut dir, leaf) = base(task, mode, create)?;
    for name in [leaf, library] {
        dir = if create { task_cache::child(&dir, name.as_ref())? } else { task_cache::local_child(&dir, name.as_ref())? };
    }
    Ok(dir)
}

pub(in crate::server::migoto) fn prepare(task: &File, choice: (&str, MigotoMode)) -> io::Result<File> {
    directory(task, choice, true)
}

// 旧清单没有 Overtone 映射时，不能回退到同游戏的 WWMI。
fn mapping(data: &Path, game: &str, mode: MigotoMode) -> io::Result<String> {
    let pin = importers(data)?
        .into_iter()
        .find(|entry| entry.game_id == game && entry.capabilities().iter().any(|capability| capability.mode == mode))
        .and_then(|entry| entry.overtone)
        .ok_or_else(|| invalid("此游戏未登记所选原生加载器。"))?;
    Ok(pin.library)
}

// 管理页、部署和会话从相同的根目录定位活动清单指定的原生库。
pub(in crate::server::migoto) fn library_path_for(
    mode: MigotoMode,
    (data, id): (&Path, &str),
    library: &str,
) -> io::Result<std::path::PathBuf> {
    Ok(task_path(data, id).join(library_root(mode)?).join(library))
}

pub(super) fn open(data: &Path, (game, id, mode): (&str, &str, MigotoMode), task: &File) -> io::Result<String> {
    let library = mapping(data, game, mode)?;
    let path = library_path_for(mode, (data, id), &library)?;
    let path = path.into_os_string().into_string().map_err(|_| invalid("Overtone 库路径不是 UTF-8。"))?;
    // 与安装和撤销共用游戏租约，禁止在已被换掉的任务中创建目录。
    let _lease = guard::game(game)?;
    same_directory(task, &task_directory(data, id)?)?;
    let root = prepare(task, (&library, mode))?;
    // 文件管理器使用绝对路径，交付前重新核对所有父目录及最终目录。
    let current = task_directory(data, id)?;
    same_directory(task, &current)?;
    same_directory(&root, &directory(&current, (&library, mode), false)?)?;
    Ok(path)
}

const LIMIT: u64 = 4 * 1024 * 1024;

fn stale() -> io::Error {
    invalid("Overtone 原生库或搭配已变化，请刷新后重试。")
}

// 读取上限同时约束描述与搭配的实际字节，文件长度不能替代读取校验。
fn read_text(dir: &File, name: &str) -> io::Result<Option<String>> {
    let Some(file) = task_cache::open_record(dir, name.as_ref())? else { return Ok(None) };
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() > LIMIT as usize {
        return Err(invalid("Overtone 描述或搭配文件超过 4 MiB。"));
    }
    Ok(Some(text))
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(super) enum Operation {
    // 列表只提供封面标记，按需预览直接返回受限位图。
    List {},
    Cover { id: String },
    // 路径仅由桌面原生选择器注入。
    Import(FolderImport),
    ImportArchive { path: String },
    Toggle { revision: String, id: String, enabled: bool },
    Remove { revision: String, id: String },
    Save { revision: String, name: String },
    Apply { revision: String, name: String },
    Delete { revision: String, name: String },
}

impl Operation {
    fn valid(&self) -> bool {
        let token = match self {
            Self::Cover { id } | Self::Toggle { id, .. } | Self::Remove { id, .. } => id,
            Self::Save { name, .. } | Self::Apply { name, .. } | Self::Delete { name, .. } => name,
            _ => return true,
        };
        // 拒绝不可能命中的修订，再在租约内核对最新目录和配置。
        self.revision().is_none_or(|revision| crate::server::game_install::manifest::hex(revision, 64))
            && !token.trim().is_empty()
            && token.len() <= 128
    }

    fn writes(&self) -> bool {
        !matches!(self, Self::List {} | Self::Cover { .. })
    }

    // 操作已有搭配不允许静默重建刚刚消失的库。
    fn creates(&self) -> bool {
        matches!(self, Self::Import(_) | Self::ImportArchive { .. })
    }

    // 导入不基于旧列表，重复检查发生在持有游戏租约的最新目录上。
    fn revision(&self) -> Option<&str> {
        match self {
            Self::Toggle { revision, .. }
            | Self::Remove { revision, .. }
            | Self::Save { revision, .. }
            | Self::Apply { revision, .. }
            | Self::Delete { revision, .. } => Some(revision),
            _ => None,
        }
    }
}

#[derive(Serialize)]
struct View {
    entries: Vec<catalog::Entry>,
    presets: Vec<String>,
    current: Option<String>,
    revision: String,
}

struct Library {
    entries: Catalog,
    profile: Profile,
}

impl Library {
    // 组合磁盘清单和当前搭配后一次交给页面，不缓存独立的 enabled 字段。
    fn read(root: Option<&File>) -> io::Result<Self> {
        let profile = Profile::read(root)?;
        let enabled = profile.enabled()?;
        let mut entries = root.map(catalog::scan).transpose()?.unwrap_or_default();
        for entry in entries.values_mut() {
            entry.enabled = enabled.contains(&entry.id);
        }
        Ok(Self { entries, profile })
    }

    fn revision(&self) -> io::Result<String> {
        // 既绑定游戏内刚保存的搭配，也绑定列表中的实际目录。换名或替换都使旧操作过期。
        let mut hash = Sha256::new();
        hash.update(self.profile.original.as_deref().unwrap_or_default());
        for entry in self.entries.values() {
            hash.update(serde_json::to_vec(&(entry, entry.identity))?);
        }
        Ok(crate::checksum::hex(hash.finalize()))
    }

    fn view(self) -> io::Result<View> {
        Ok(View {
            revision: self.revision()?,
            presets: self.profile.names()?,
            current: self.profile.current().map(str::to_owned),
            entries: self.entries.into_values().collect(),
        })
    }

    fn entry(&self, id: &str) -> io::Result<&catalog::Entry> {
        let item = self.entries.get(id);
        item.ok_or_else(stale)
    }

    fn check(&self, op: &Operation) -> io::Result<()> {
        if let Some(previous) = op.revision()
            && previous != self.revision()?
        {
            return Err(stale());
        }
        Ok(())
    }

    // 只有变更搭配的操作才增加序号，重复启停不写文件。
    fn toggle(mut self, root: &File, id: &str, enabled: bool) -> io::Result<()> {
        let item = self.entries.get(id).ok_or_else(stale)?;
        if item.enabled == enabled {
            return Ok(());
        }
        self.profile.toggle(item, enabled)?;
        self.profile.persist(root)
    }

    fn change(self, (task, root, mode): (&File, &File, MigotoMode), op: Operation) -> io::Result<()> {
        self.check(&op)?;
        // 移除和导入仅处理指定的包，绝不重写已有搭配。
        match op {
            Operation::Import(source) => catalog::import(root, &self.entries, (Path::new(&source.path), false)),
            Operation::ImportArchive { path } => catalog::import(root, &self.entries, (Path::new(&path), true)),
            Operation::Remove { id, .. } => self.entry(&id)?.remove(root, &base(task, mode, false)?.0),
            Operation::Toggle { id, enabled, .. } => self.toggle(root, &id, enabled),
            preset => self.change_preset(root, preset),
        }
    }

    // 方案操作不解析目录，只变更当前库的配置文档。
    fn change_preset(mut self, root: &File, op: Operation) -> io::Result<()> {
        match op {
            Operation::Save { name, .. } => self.profile.save_as(&name)?,
            Operation::Apply { name, .. } => self.profile.apply(&name)?,
            Operation::Delete { name, .. } => self.profile.delete(&name)?,
            _ => return Err(stale()),
        }
        self.profile.persist(root)
    }
}

pub(super) fn run((game, id, mode): (&str, &str, MigotoMode), operation: Operation, out: impl Write) -> io::Result<()> {
    if !operation.valid() {
        return Err(invalid("原生 Mod 操作的条目或修订无效。"));
    }
    // 先固定数据布局和本次游戏的写资格，避免与游戏内 Home 同时写配置。
    let writes = operation.writes();
    let _layout = writes.then(locations::writer_session).transpose()?;
    let _lease = writes.then(|| guard::game(game)).transpose()?;
    let data = UserDirs::current()?.data_dir();
    let library = mapping(&data, game, mode)?;
    // 必须同时验证数据库登记和任务目录身份，独立导入不会跟到外部游戏盘。
    let task = registered_workspace((game, id), &data)?.ok_or_else(stale)?;
    same_directory(&task, &task_directory(&data, id)?)?;
    // 查询不创建目录。只有导入动作被允许初始化尚不存在的原生库。
    let create = operation.creates();
    let root = optional(directory(&task, (&library, mode), create))?;
    let mut state = Library::read(root.as_ref())?;
    if let Operation::Cover { id } = operation {
        return state.entry(&id)?.preview(root.as_ref().ok_or_else(stale)?, out);
    }
    // 写入前再次固定目标。回执以实际落盘后重读的配置为准。
    if writes {
        let dir = root.as_ref().ok_or_else(stale)?;
        same_directory(dir, &directory(&task_directory(&data, id)?, (&library, mode), false)?)?;
        state.change((&task, dir, mode), operation)?;
        state = Library::read(Some(dir))?;
    }
    serde_json::to_writer(out, &state.view()?).map_err(io::Error::from)
}

#[cfg(test)]
#[test]
fn native_operations_require_one_item_and_fresh_revision() {
    use serde_json::json;
    let revision = "a".repeat(64);
    // 原生库拒绝批量操作，涉及搭配和启停的请求不能省略修订。
    for op in [
        json!({"kind":"toggle","id":"coat","enabled":false,"revision":"old"}),
        json!({"kind":"toggle","id":"coat","enabled":1,"revision":revision}),
        json!({"kind":"change","action":"enable","ids":["a"]}),
        json!({"kind":"delete","name":"abc"}),
        json!({"kind":"cover","id":"   "}),
        json!({"kind":"save","name":"界".repeat(43),"revision":revision}),
    ] {
        assert!(!serde_json::from_value::<Operation>(op).is_ok_and(|op| op.valid()));
    }
}
