//! 游戏运行声明只引用随包模块和加载器 ID，不能提供宿主路径或额外的加载协议。

use super::{files, invalid, model, registry};
use crate::server::{game_launch::runtime::require_environment, migoto::MigotoMode, resource_updater::Disk};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io,
    path::Path,
};

// 要求显式表，避免将位置数组解成结构体。空列表表示本游戏禁用全部加载器。
#[derive(Deserialize)]
#[serde(try_from = "toml::Table")]
pub(super) struct Binding {
    environment: String,
    loaders: Vec<MigotoMode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    environment: String,
    loaders: Vec<MigotoMode>,
}

impl TryFrom<toml::Table> for Binding {
    type Error = io::Error;

    fn try_from(table: toml::Table) -> io::Result<Self> {
        // 模式在反序列化时已通过运行注册表解析，加载环境也与启动流程共用校验结果。
        let value: Declaration = table.try_into().map_err(invalid)?;
        require_environment(&value.environment)?;
        let mut ids = HashSet::new();
        if value.loaders.iter().any(|mode| !ids.insert(mode.folder())) {
            return Err(invalid("游戏的 runtime.loaders 重复声明加载器"));
        }
        Ok(Self { environment: value.environment, loaders: value.loaders })
    }
}

fn read_binding(root: &File, name: &str, selected: Option<&str>) -> io::Result<Option<(String, Binding)>> {
    let folder = files::directory(root, name)?;
    let Some((_, mut header)) = registry::game_source(&folder)? else { return Ok(None) };
    // 旧包允许省略 runtime。只在目标 ID 匹配后解析策略，避免一个游戏配置异常影响其他游戏。
    let Some(runtime) = header.remove("runtime") else { return Ok(None) };
    let id = header.get("id").and_then(toml::Value::as_str).filter(|id| model::game_id(id));
    if selected.is_some_and(|target| id != Some(target)) {
        return Ok(None);
    }
    let id = id.ok_or_else(|| invalid("运行声明所属的游戏 ID 无效"))?;
    let binding = runtime.try_into().map_err(|error| invalid(format!("runtime 无效：{error}")))?;
    Ok(Some((id.to_owned(), binding)))
}

fn bindings(disk: &Disk, selected: Option<&str>) -> io::Result<BTreeMap<String, Binding>> {
    // 两个查询共用资源目录句柄和 ID 去重。找不到 Game 目录表示没有明确绑定。
    let mut bindings = BTreeMap::new();
    let Some(root) = disk.existing_games()? else { return Ok(bindings) };
    for name in files::folders(&root)? {
        let source =
            read_binding(&root, &name, selected).map_err(|e| io::Error::new(e.kind(), format!("Game/{name}/sources.toml：{e}")))?;
        let Some((id, binding)) = source else { continue };
        if bindings.insert(id.clone(), binding).is_some() {
            return Err(invalid(format!("多个游戏清单声明了 {id} 的运行配置")));
        }
    }
    Ok(bindings)
}

pub(in crate::server) fn runtime_environment(data: &Path, id: &str) -> io::Result<Option<String>> {
    match Disk::try_observe(data) {
        Ok(disk) => Ok(bindings(&disk, Some(id))?.remove(id).map(|binding| binding.environment)),
        // 独立导入的旧档案允许使用声明的默认环境。
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 一个导入器快照只遍历一次活动游戏清单，不依赖安装收据、图片或数据库登记。
pub(in crate::server) fn loader_bindings(data: &Path) -> io::Result<BTreeMap<String, Vec<MigotoMode>>> {
    // 更新期间不等待写锁，也不能把暂时无法读取的配置误判成旧包。
    let entries = bindings(&Disk::try_observe(data)?, None)?;
    Ok(entries.into_iter().map(|(id, binding)| (id, binding.loaders)).collect())
}
