//! 运行策略使用随包资源根或开发宿主明确选定的工作树，不能被当前目录或用户档案重定向。
use super::local::{FileSource, open_regular_file};
use super::{open_existing, open_local_dir};
use crate::server::resource_version::ResourceVersion;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
};

pub(crate) mod release;
mod snapshot;

const LIMIT: u64 = 1 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    abi: Option<u32>,
    version: Option<ResourceVersion>,
    distribution: Option<String>,
    modules: BTreeMap<String, String>,
}

// 调用方只提供逻辑名。既有调用的扩展名不参与路径解析，旧平铺目录不能作为备用来源。
pub(crate) fn runtime<T: DeserializeOwned>(name: &str) -> io::Result<T> {
    let key = name.strip_suffix(".toml").unwrap_or(name);
    // 发布预检、运行会话和独立助手读取自己已固定的声明。
    let result = || {
        if let Some(value) = release::candidate_value(key)? {
            return Ok(value);
        }
        if let Some(snapshot) = release::session()? {
            return snapshot.value(key);
        }
        release::selected()?.value(key)
    };
    result().map_err(|error: io::Error| {
        io::Error::new(error.kind(), format!("无法按 Runtime/sources.toml 读取运行模块 {key}，请恢复资源：{error}"))
    })
}

// 可能公开宿主私有信息的声明仅由程序随包资源提供。
pub(crate) fn bundled_runtime<T: DeserializeOwned>(key: &str) -> io::Result<T> {
    Declarations::bundled()?.document(key)
}

// 目录和来源一起固定。只有程序自身的安装布局可选择随包读取规则。
struct Declarations {
    root: File,
    installed: bool,
}

impl Declarations {
    fn bundled() -> io::Result<Self> {
        let (path, installed) = release::bundle_location()?;
        Ok(Self { root: open_existing(&path)?, installed })
    }

    fn selected() -> io::Result<Self> {
        match crate::server::development::storage_resources()? {
            Some(root) => Ok(Self { root: open_existing(&root.join("Runtime"))?, installed: false }),
            None => Self::bundled(),
        }
    }
}

// 版本表在开发模式使用实际工作树头部，不读取或建立已安装的运行选择。
pub(crate) fn worktree_version() -> io::Result<Option<ResourceVersion>> {
    let Some(root) = crate::server::development::storage_resources()? else { return Ok(None) };
    let directory = match open_existing(&root.join("Runtime")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let index: Index = decode_declaration(&read_bytes(&directory, "sources.toml", LIMIT)?)?;
    index.check()?;
    Ok(index.version)
}

// 逻辑名与路径分量共用标识符规则，与 JS 和打包端允许的字符集保持一致。
fn identifier(name: &str) -> bool {
    (1..=96).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

// 原始分量逐个校验，不能用 Path 提前折叠空段、点段或重复分隔符。
pub(in crate::server) fn valid_path(path: &str) -> bool {
    let Some(stem) = path.strip_suffix(".toml") else { return false };
    (2..=9).contains(&stem.split('/').count()) && stem.split('/').all(identifier)
}

impl Index {
    fn check(&self) -> io::Result<()> {
        // 旧索引没有显式 ABI，仍按第一版解析，未知协议必须在读取模块之前拒绝。
        if self.abi.is_some_and(|abi| abi != release::ABI) {
            return Err(io::Error::other("Runtime 索引 ABI 与当前主程序不兼容"));
        }
        // 缺省版号只保留给旧随包资源；显式版号必须使用 Runtime 的点分格式。
        if self.modules.is_empty() || matches!(self.version, Some(ResourceVersion::Legacy(_))) {
            return Err(io::Error::other("运行索引需要非空模块表，version 应为规范的 major.minor.patch"));
        }
        self.check_paths()
    }

    fn check_paths(&self) -> io::Result<()> {
        // 保持与前端和打包脚本相同的路径集合约束。
        let mut names = BTreeSet::new();
        let mut paths = BTreeSet::new();
        // 大小写不同的路径在部分安装介质上会指向同一个文件。
        for (name, path) in &self.modules {
            if !identifier(name)
                || !valid_path(path)
                || !names.insert(name.to_ascii_lowercase())
                || !paths.insert(path.to_ascii_lowercase())
            {
                return Err(io::Error::other(format!("运行模块名称或路径无效、重复：{name}")));
            }
        }
        if self.distribution.as_ref().is_some_and(|path| !valid_path(path) || paths.contains(&path.to_ascii_lowercase())) {
            return Err(io::Error::other("Runtime 随包信任声明的路径无效"));
        }
        Ok(())
    }

    fn resolve(&self, key: &str) -> io::Result<&str> {
        self.check()?;
        let path = self.modules.get(key).ok_or_else(|| io::Error::other(format!("运行索引缺少模块 {key}")))?;
        Ok(path.as_str())
    }
}

impl Declarations {
    fn document<T: DeserializeOwned>(&self, name: &str) -> io::Result<T> {
        let index: Index = decode_declaration(&self.read_path("sources.toml", LIMIT)?)?;
        let path = index.resolve(name)?;
        let bytes = self.read_path(path, LIMIT)?;
        decode_declaration(&bytes).map_err(|error| io::Error::other(format!("Runtime/{path}：{error}")))
    }

    fn read_path(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        // 索引、随包策略和各级模块共用来源与逐级打开规则。
        let entry = |dir: &File, name: &str| {
            let source = if self.installed { FileSource::Installed(dir) } else { FileSource::Local(dir) };
            read_file(source, name, limit)
        };
        let Some((parents, leaf)) = path.rsplit_once('/') else {
            return entry(&self.root, path);
        };
        // 逐层禁止跨挂载，避免子目录将随包权限带到另一棵文件树。
        let mut dir = self.root.try_clone()?;
        for component in parents.split('/') {
            dir = open_local_dir(&dir, component.as_ref(), |_| Ok(()))?;
        }
        entry(&dir, leaf)
    }
}

// 活动选择、历史记录和开发版号始终按本地文件读取，不能继承随包规则。
fn read_bytes(dir: &File, name: &str, limit: u64) -> io::Result<Vec<u8>> {
    read_file(FileSource::Local(dir), name, limit)
}

fn read_file(source: FileSource<'_>, name: &str, limit: u64) -> io::Result<Vec<u8>> {
    // 已超限的文件不必读入，后续限量读取还会检查竞态增长。
    let file = open_regular_file(source, name.as_ref(), |meta| {
        if meta.len() > limit {
            return Err(io::Error::other(format!("运行文件 {name} 超过字节数上限 {limit}")));
        }
        Ok(())
    })?
    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("缺少运行文件 {name}")))?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other(format!("运行文件 {name} 超过字节数上限 {limit}")));
    }
    Ok(bytes)
}

fn decode_declaration<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    // 先由 TOML 校验键和表定义，再投影为具体声明。不可在这里合并重复键。
    let document: toml::Table = toml::from_slice(bytes).map_err(io::Error::other)?;
    if document.is_empty() {
        return Err(io::Error::other("运行声明为空"));
    }
    if !portable_table(&document) {
        return Err(io::Error::other("运行声明不能包含保留键、非有限数值或未引号包围的日期时间"));
    }
    document.try_into().map_err(io::Error::other)
}

// 声明中的标量也会写入 JSON 进程快照。禁止将非有限浮点数变成 null，或让日期变成内部对象。
fn portable_table(table: &toml::Table) -> bool {
    // 和前端相同，不能沿原型对象的名称访问表项。
    table.iter().all(|(key, value)| !matches!(key.as_str(), "__proto__" | "constructor" | "prototype") && portable(value))
}

fn portable(value: &toml::Value) -> bool {
    match value {
        toml::Value::Float(number) => number.is_finite(),
        toml::Value::Datetime(_) => false,
        toml::Value::Array(items) => items.iter().all(portable),
        toml::Value::Table(table) => portable_table(table),
        _ => true,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    #[serde(skip)]
    version: Option<ResourceVersion>,
    module_paths: BTreeMap<String, String>,
    data: BTreeMap<String, toml::Table>,
}

impl Snapshot {
    // 构建声明树时将索引与所有模块作为一个整体快照。
    fn load(index: Index, mut module: impl FnMut(&str) -> io::Result<Vec<u8>>) -> io::Result<Self> {
        index.check()?;
        let data =
            index.modules.iter().map(|(key, path)| Ok((key.clone(), decode_declaration(&module(path)?)?))).collect::<io::Result<_>>()?;
        Ok(Self { version: index.version, module_paths: index.modules, data })
    }

    fn desktop_projection(&self) -> io::Result<serde_json::Value> {
        // 模块原文仍是 TOML，窗口只接收业务控制所需的声明数据。
        const MODULES: &[&str] = &[
            "gameRuntimeDefaults",
            "gameRuntimeForm",
            "gameProfileDefaults",
            "loaders",
            "loaderPolicy",
            "modWorkspaces",
            "toolSettings",
            "componentLibraries",
            "gameEnvironments",
            "modPreferences",
            "websiteCatalog",
        ];
        let mut data = serde_json::Map::new();
        for key in MODULES {
            let module = self.data.get(*key);
            if let Some(module) = module {
                data.insert(key.to_string(), serde_json::to_value(module)?);
            }
        }
        // 参数提示通过同一份快照的业务入口计算，避免前端复制环境规则。
        if data.contains_key("gameEnvironments") {
            let tokens = crate::server::game_launch::runtime::argument_tokens()?;
            data.insert("gameArgumentTokens".into(), serde_json::to_value(tokens)?);
        }
        Ok(serde_json::json!({"version": self.version, "modulePaths": self.module_paths, "data": data}))
    }

    // 从已核验快照投影业务类型，结构失败保留 TOML 解码原因。
    fn value<T: DeserializeOwned>(&self, key: &str) -> io::Result<T> {
        let module = self.data.get(key);
        module.ok_or_else(|| io::Error::other(format!("运行索引缺少模块 {key}")))?.clone().try_into().map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests;
