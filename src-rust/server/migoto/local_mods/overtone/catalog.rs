//! 以描述文件所在目录为包边界。列表与修改都从本轮扫描解析身份，前端不提交路径。

use super::super::{archive, local_archive, mod_files};
use super::{invalid, read_text, stale};
use crate::server::{
    filesystem::{descriptor, open_existing},
    migoto::artifacts::library,
    task_cache::{child, local_child, open_record},
};
use rustix::fs::{FileType, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

// 只读库管理需要的字段，渲染资源和开关留在原始文件里。
#[derive(Deserialize)]
struct Manifest {
    id: String,
    name: String,
    #[serde(default)]
    object: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    pub id: String,
    name: String,
    object: String,
    pub relative_path: String,
    pub enabled: bool,
    has_cover: bool,
    // 同名目录被替换时，旧页面的操作必须失效。
    #[serde(skip)]
    pub identity: (u64, u64),
}

// ID 为不透明标识，不能从名称或当前目录反推。
fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && !id.chars().any(char::is_control)
}

fn manifest(dir: &File) -> io::Result<Option<Manifest>> {
    // 没有描述文件的目录仍可向下扫描，声明读取失败则应终止整次操作。
    let Some(text) = read_text(dir, &library()?.manifest)? else { return Ok(None) };
    let item: Manifest = toml::from_str(&text).map_err(|_| invalid("Overtone 原生 Mod 描述无效。"))?;
    if !valid_id(&item.id) || item.name.trim().is_empty() || item.name.len() > 512 || item.object.len() > 256 {
        return Err(invalid("Overtone Mod 的标识、名称或角色无效。"));
    }
    Ok(Some(item))
}

fn cover(dir: &File) -> io::Result<Option<File>> {
    // 按受信任声明的顺序查找位图，不解析描述文件提供的绝对地址或网络链接。
    for name in &library()?.covers {
        if let Some(file) = open_record(dir, name.as_ref())?
            && file.metadata()?.len() <= 4 * 1024 * 1024
        {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

impl Entry {
    fn new(dir: &File, path: String, item: Manifest) -> io::Result<Self> {
        // 列表只暴露封面是否存在，图像内容在显式预览时再读取。
        let meta = dir.metadata()?;
        let has_cover = cover(dir)?.is_some();
        Ok(Self {
            id: item.id,
            name: item.name,
            object: item.object,
            relative_path: path,
            enabled: false,
            has_cover,
            identity: (meta.dev(), meta.ino()),
        })
    }

    // 路径来自服务端扫描。重新打开各层时仍拒绝挂载、链接和非本次看到的目录。
    fn resolve<'a>(&'a self, root: &File) -> io::Result<(File, &'a str, File)> {
        let mut parent = root.try_clone()?;
        let mut parts = self.relative_path.split('/');
        let leaf = parts.next_back().ok_or_else(stale)?;
        for part in parts {
            parent = local_child(&parent, part.as_ref())?;
        }
        let dir = local_child(&parent, leaf.as_ref())?;
        let meta = dir.metadata()?;
        if self.identity != (meta.dev(), meta.ino()) || manifest(&dir)?.is_none_or(|m| m.id != self.id) {
            return Err(stale());
        }
        Ok((parent, leaf, dir))
    }

    // 即使检查大小后文件增长，也不能跨越单图传输预算。
    pub fn preview(&self, root: &File, out: impl Write) -> io::Result<()> {
        let (_, _, dir) = self.resolve(root)?;
        let file = cover(&dir)?.ok_or_else(stale)?;
        let mut bytes = Vec::new();
        file.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err(invalid("Mod 封面超过 4 MiB。"));
        }
        crate::server::game_media::bitmap::reply(&bytes, out)
    }

    pub fn remove(&self, root: &File, base: &File) -> io::Result<()> {
        if self.enabled {
            return Err(invalid("请先禁用此 Mod。"));
        }
        // 可恢复移除，绝不递归清空手工放置的目录，也不改写可能引用它的搭配。
        let removed = child(base, library()?.removed.as_ref())?;
        let batch = child(&removed, uuid::Uuid::new_v4().simple().to_string().as_ref())?;
        let (parent, leaf, _dir) = self.resolve(root)?;
        renameat_with(&parent, leaf, &batch, leaf, RenameFlags::NOREPLACE)?;
        parent.sync_all()?;
        batch.sync_all()
    }
}

pub(super) type Catalog = BTreeMap<String, Entry>;

pub(super) fn scan(root: &File) -> io::Result<Catalog> {
    let mut found = Catalog::new();
    // 隐藏目录包括运行库自己的索引与备份；跨目录的同一原生 ID 不能确定启停目标。
    walk(root, ("", 0), &mut found)?;
    Ok(found)
}

// 只进入可见的真实目录，名称在目录树中逐层拼接。
fn subdirectory(parent: &File, name: &std::ffi::OsStr) -> io::Result<Option<String>> {
    if mod_files::entry_type(parent, name)? != FileType::Directory {
        return Ok(None);
    }
    let leaf = name.to_str().ok_or_else(|| invalid("原生库包含非 UTF-8 目录。"))?;
    Ok((!leaf.starts_with('.')).then(|| leaf.to_owned()))
}

fn walk(parent: &File, (prefix, depth): (&str, usize), found: &mut Catalog) -> io::Result<()> {
    if depth > 32 || found.len() > 4096 {
        return Err(invalid("Overtone 目录层级或数量超过管理上限。"));
    }
    for entry in fs::read_dir(descriptor(parent))? {
        let name = entry?.file_name();
        let Some(leaf) = subdirectory(parent, &name)? else { continue };
        let dir = local_child(parent, &name)?;
        let path = format!("{prefix}{leaf}");
        // 模型、纹理等子目录不单独列出，也不会因同包内的资源被再次计数。
        if let Some(item) = manifest(&dir)? {
            let row = Entry::new(&dir, path, item)?;
            if found.insert(row.id.clone(), row).is_some() {
                return Err(invalid("原生库中存在重复的 Mod ID，请先整理重复目录。"));
            }
        } else {
            walk(&dir, (&format!("{path}/"), depth + 1), found)?;
        }
    }
    Ok(())
}

// 归档沿用 Mod 介质的解包预算，文件夹则逐层核对句柄后复制。
fn fill(dir: &File, path: &Path, compressed: bool) -> io::Result<()> {
    if compressed {
        return archive::extract_mod(local_archive(path)?, dir);
    }
    let source = open_existing(path)?;
    // 当选择了上级目录时，不能让复制过程把自己的暂存结果当作输入。
    if fs::read_link(descriptor(dir))?.starts_with(fs::read_link(descriptor(&source))?) {
        return Err(invalid("请选择单个原生 Mod 文件夹。"));
    }
    mod_files::copy_package(&source, dir)
}

pub(super) fn import(root: &File, found: &Catalog, (path, compressed): (&Path, bool)) -> io::Result<()> {
    // 与 WWMI 共用受限解包和复制，识别依据仅是原生描述文件。允许压缩包裹一层目录。
    let stage = tempfile::Builder::new().prefix(".import-").tempdir_in(descriptor(root))?;
    let stage_leaf = stage.path().file_name().ok_or_else(stale)?;
    let dir = local_child(root, stage_leaf)?;
    fill(&dir, path, compressed)?;
    let (parent, leaf, item) = package((root, stage_leaf), &dir)?;
    if found.contains_key(&item.id) {
        return Err(invalid("原生库中已有该 Mod ID。"));
    }
    // 名称只取选择器返回的文件名。隐藏目录不会进入游戏库，不允许导入为隐藏名称。
    let name = if compressed { path.file_stem() } else { path.file_name() };
    let name = name.and_then(|s| s.to_str()).filter(|s| !s.starts_with('.') && !s.contains('\\')).ok_or_else(missing)?;
    // 同名包即使 ID 不同也不能相互覆盖，失败由暂存目录负责回收。
    renameat_with(parent, &leaf, root, name, RenameFlags::NOREPLACE)?;
    root.sync_all()
}

fn missing() -> io::Error {
    match library() {
        Ok(settings) => invalid(format!("请选择含有 {} 的单个原生 Mod。", settings.manifest)),
        Err(error) => error,
    }
}

// 包装目录只能有一个候选包。其他内容的归属无法确认，必须拒绝整个导入。
fn package<'a>((root, stage): (&'a File, &std::ffi::OsStr), dir: &'a File) -> io::Result<(&'a File, std::ffi::OsString, Manifest)> {
    if let Some(item) = manifest(dir)? {
        return Ok((root, stage.to_owned(), item));
    }
    let mut entries = fs::read_dir(descriptor(dir))?;
    let inner = entries.next().transpose()?.ok_or_else(missing)?.file_name();
    if entries.next().transpose()?.is_some() {
        return Err(missing());
    }
    let inner_dir = local_child(dir, &inner)?;
    let item = manifest(&inner_dir)?.ok_or_else(missing)?;
    Ok((dir, inner, item))
}
