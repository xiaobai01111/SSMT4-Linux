//! 预检只读取；实际还原持活动配置目录的排他锁，并在覆盖前保全同卷原件。
//! 恢复请求按业务 scope 定位文件；归档没有权限给出绝对写入路径。

use super::{Item, LOG, excluded, invalid, preserve, private_field, raw_file, scope};
use crate::server::{
    config::{Config, Scope, Settings, game, read_settings, storage, validation::render_document},
    filesystem::{descriptor, open_child, open_existing, write_at},
    logging::storage_policy::{self, StoragePolicy},
};
use rustix::fs::{AtFlags, unlinkat};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    path::Path,
};

// 待写入的文档已按当前格式重编码；`None` 表示经校验的删除后态。
struct Publication {
    parent: File,
    name: String,
    text: Option<String>,
}

impl Publication {
    fn apply(self) -> io::Result<()> {
        let name = OsStr::new(&self.name);
        preserve(&self.parent, name)?;
        match self.text {
            Some(text) => write_at(&self.parent, name, |file| file.write_all(text.as_bytes())),
            None => unlink_original(&self.parent, name),
        }
    }
}

// 缺失的目标已达到删除后态；其他错误不得当成删除成功。
fn unlink_original(parent: &File, name: &OsStr) -> io::Result<()> {
    match unlinkat(parent, name, AtFlags::empty()) {
        Ok(()) => parent.sync_all(),
        Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

// 保留策略有独立的校验器和目录归属约束，不从普通配置构造它。
fn log_policy(root: &File, item: &Item, deleted: bool) -> io::Result<Publication> {
    if item.key != "policy" {
        return Err(invalid());
    }
    storage_policy::check_owner(root)?;
    let name = storage_policy::NAME;
    let original = raw_file(root, OsStr::new(name))?;
    drop(original);
    let text = if deleted {
        None
    } else {
        let policy = serde_json::from_value::<StoragePolicy>(item.value["policy"].clone()).map_err(|_| invalid())?.validate()?;
        Some(serde_json::to_string(&policy)?)
    };
    Ok(Publication { parent: root.try_clone()?, name: name.into(), text })
}

// 预检不得创建 games；仅准备发布非删除候选时允许创建它。
fn target(root: &File, scope: Scope<'_>, create: bool) -> io::Result<Option<(File, String)>> {
    let Scope::Game(id) = scope else { return Ok(Some((root.try_clone()?, "global.conf".into()))) };
    let games = match game::open_directory(root) {
        Ok(dir) => dir,
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        Err(_) if !create => return Ok(None),
        Err(_) => open_child(root, Path::new("games"))?,
    };
    Ok(Some((games, format!("{id}.conf"))))
}

fn private(scope: Scope<'_>, key: &str, value: &str) -> bool {
    excluded(scope, key) || private_field(key, value)
}

// 归档字段在合并现场私密字段前再次验证，既拒绝错置归属也拒绝私密副本。
fn archived_fields(item: &Item, scope: Scope<'_>) -> io::Result<Settings> {
    if item.value["scope"].as_str() != Some(item.key.as_str()) {
        return Err(invalid());
    }
    let fields: Settings = serde_json::from_value(item.value["fields"].clone()).map_err(|_| invalid())?;
    if fields.iter().any(|(key, value)| private(scope, key, value)) {
        return Err(invalid());
    }
    Config::validate(scope, &fields).map_err(|_| invalid())?;
    Ok(fields)
}

// 只能从通过正常解析的同作用域文件合并凭据。损坏字节只保存在原件中。
// 对权限等 I/O 错误拒绝发布；旧值读不到时不能声称已保全。
fn current_fields(scope: Scope<'_>, path: &Path) -> io::Result<Option<Settings>> {
    let Some(text) = storage::read_optional(path)? else { return Ok(None) };
    read_settings(scope, &text).map(|(fields, _)| Some(fields))
}

fn render(scope: Scope<'_>, mut fields: Settings, current: io::Result<Option<Settings>>) -> io::Result<String> {
    let values = match current {
        Ok(values) => values,
        Err(e) if e.kind() == io::ErrorKind::InvalidData => None,
        Err(e) => return Err(e),
    };
    for (key, value) in values.into_iter().flatten().filter(|(key, value)| private(scope, key, value)) {
        if fields.insert(key, value).is_some() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Existing configuration credentials must be retained"));
        }
    }
    Ok(render_document(scope, &fields))
}

// tombstone 只授权删除普通配置，不授权删凭据或尚未迁入数据库的档案。
fn check_deletion(scope: Scope<'_>, current: Option<Settings>) -> io::Result<()> {
    if current.into_iter().flatten().any(|(key, value)| private(scope, &key, &value)) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Remove live configuration credentials separately"));
    }
    Ok(())
}

// 先解码可信候选再检查活动文件。无效归档不能创建空目录或留下半成品。
fn publication(root: &File, item: &Item, create: bool) -> io::Result<Option<Publication>> {
    if item.value["formatVersion"] != 1 {
        return Err(invalid());
    }
    let deleted = item.value["deleted"] == true;
    if item.kind == LOG {
        return log_policy(root, item, deleted).map(Some);
    }
    let scope = scope(item)?;
    let fields = (!deleted).then(|| archived_fields(item, scope)).transpose()?;
    let Some((parent, name)) = target(root, scope, create && !deleted)? else { return Ok(None) };
    let original = raw_file(&parent, OsStr::new(&name))?;
    drop(original);
    let current = current_fields(scope, &descriptor(&parent).join(&name));
    let text = match fields {
        Some(fields) => Some(render(scope, fields, current)?),
        None => {
            check_deletion(scope, current?)?;
            None
        }
    };
    Ok(Some(Publication { parent, name, text }))
}

// 恢复协调者持布局独占租约；这里不再调用会重入共享租约的 Config 入口。
pub(in crate::server::metadata) fn preflight(_: &Path, config: &Path, item: &Item) -> io::Result<()> {
    let root = open_existing(config)?;
    publication(&root, item, false).map(drop)
}

// 活动目录锁覆盖读取、原件保全与发布，防止和正常配置写者交错。
pub(in crate::server::metadata) fn restore(_: &Path, config: &Path, item: &Item) -> io::Result<()> {
    let root = open_existing(config)?;
    root.lock()?;
    publication(&root, item, true)?.map_or(Ok(()), Publication::apply)
}
