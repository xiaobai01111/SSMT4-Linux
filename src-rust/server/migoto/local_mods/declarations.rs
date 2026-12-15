//! 同一份运行声明决定安装、部署、启动遮蔽和管理页展示的目录。
use super::{ModWorkspace, ROOT, invalid};
use crate::server::game_install::manifest::{component_key, valid_id, validate_path};
use serde::{
    Deserialize,
    de::{Error, MapAccess, Visitor},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, io,
    sync::LazyLock,
};

pub(in crate::server::migoto) struct Workspaces(BTreeMap<String, WorkspaceLayout>);

// 在构造映射前拒绝重复键。任何解码入口都不能以最后出现的路径覆盖先前的声明。
struct Entries;

impl<'de> Visitor<'de> for Entries {
    type Value = Workspaces;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("Mod 工作区映射")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Workspaces, A::Error> {
        let mut entries = BTreeMap::new();
        while let Some((id, layout)) = input.next_entry::<String, WorkspaceLayout>()? {
            // 队列历史使用冒号作为分隔符，前端会把键用于对象索引。
            if !valid_id(&id) || matches!(id.as_str(), "constructor" | "__proto__" | "prototype") {
                return Err(A::Error::custom("工作区标识无效。"));
            }
            if entries.insert(id, layout).is_some() {
                return Err(A::Error::custom("工作区标识重复。"));
            }
        }
        Ok(Workspaces(entries))
    }
}

impl<'de> Deserialize<'de> for Workspaces {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        decoder.deserialize_map(Entries)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct WorkspaceLayout {
    pub mods: String,
    pub disabled: String,
    pub shaders: String,
    // 展示字段只供界面消费。旧版声明可省略，仍对出现的字段执行类型校验。
    #[serde(default, rename = "title")]
    _title: String,
    #[serde(default, rename = "renderer")]
    _renderer: String,
    #[serde(default, rename = "order")]
    _order: u32,
}

pub(super) struct Names<'a> {
    pub group: &'a str,
    pub mods: &'a str,
    pub disabled: &'a str,
    pub shaders: &'a str,
}

// 禁止按路径字符串直接打开。目录形状先经统一校验，实际访问再逐项核验文件句柄。
fn split(path: &str) -> io::Result<(&str, &str)> {
    path.rsplit_once('/').ok_or_else(|| invalid("Mod 工作区缺少父目录。"))
}

impl WorkspaceLayout {
    // 对已核验的布局只借用分量，不把路径转换成操作系统可能折叠的形式。
    pub(super) fn names(&self) -> io::Result<Names<'_>> {
        let (parent, mods) = split(&self.mods)?;
        let (_, group) = split(parent)?;
        let (_, disabled) = split(&self.disabled)?;
        let (_, shaders) = split(&self.shaders)?;
        Ok(Names { group, mods, disabled, shaders })
    }

    fn validate(&self) -> io::Result<&str> {
        // 工作区同时被 Linux 和 Wine 访问，复用游戏正文路径的保留名与分量检查。
        for path in [&self.mods, &self.disabled, &self.shaders] {
            validate_path(path)?;
        }
        let names = self.names()?;
        let (parent, _) = split(&self.mods)?;
        // Mod 是安装登记预留的唯一任务根。禁止进入游戏正文、Prefix 或 .config。
        if split(parent)?.0 != ROOT || names.group.starts_with('.') || names.mods.starts_with('.') || names.shaders.starts_with('.') {
            return Err(invalid("Mod 工作区超出任务预留目录。"));
        }
        if split(&self.shaders)?.0 != parent || component_key(names.shaders) == component_key(names.mods) {
            return Err(invalid("Mod 和着色器目录必须是互不冲突的同级目录。"));
        }
        // 隐藏仓必须从同一个已打开的启用目录出发，不能借绝对路径跨任务。
        if split(&self.disabled)?.0 != self.mods || !names.disabled.starts_with('.') {
            return Err(invalid("禁用 Mod 必须位于启用目录的隐藏子目录。"));
        }
        Ok(names.group)
    }

    pub(in crate::server::migoto) fn check_native(&self, path: &str, removed: &str) -> io::Result<()> {
        validate_path(path)?;
        let names = self.names()?;
        let (base, library) = split(path)?;
        let (parent, owner) = split(base)?;
        // 原生库及其回收目录不能与普通包或着色器共用目录。
        if parent != split(&self.mods)?.0
            || owner.starts_with('.')
            || library.starts_with('.')
            || [names.mods, names.shaders].iter().any(|leaf| component_key(leaf) == component_key(owner))
            || component_key(library) == component_key(removed)
        {
            return Err(invalid("原生 Mod 库目录与工作区冲突。"));
        }
        Ok(())
    }
}

impl Workspaces {
    pub(in crate::server::migoto) fn layout(&self, id: &str) -> Option<&WorkspaceLayout> {
        self.entry(id).map(|(_, layout)| layout)
    }

    // 同一条记录提供布局与固定标识，队列可借用已校验的键。
    fn entry(&self, id: &str) -> Option<(&String, &WorkspaceLayout)> {
        self.0.get_key_value(id)
    }

    fn checked(self) -> io::Result<Self> {
        if self.0.is_empty() || self.0.len() > 128 {
            return Err(invalid("Mod 工作区清单为空或数量超限。"));
        }
        // Linux 上看似不同的大小写和组合字符，映射到 Wine 后可能是同一目录。
        let mut groups = BTreeSet::new();
        for entry in self.0.values() {
            if !groups.insert(component_key(entry.validate()?)) {
                return Err(invalid("不同 Mod 工作区不能共用任务子目录。"));
            }
        }
        Ok(self)
    }
}

// 服务生命周期固定同一版声明。校验失败不能改用默认目录或另一工作区。
static WORKSPACES: LazyLock<io::Result<Workspaces>> = LazyLock::new(read_workspaces);

pub(in crate::server::migoto) fn read_workspaces() -> io::Result<Workspaces> {
    crate::distribution::runtime::<Workspaces>("modWorkspaces.toml")?.checked()
}

fn workspaces() -> io::Result<&'static Workspaces> {
    WORKSPACES.as_ref().map_err(|error| invalid(error.to_string()))
}

impl ModWorkspace {
    // 加载器目录已经读取并核验同一份工作区声明。借用其固定键，避免运行时重复反序列化。
    pub(in crate::server::migoto) fn declared(id: &'static str) -> Self {
        Self(id)
    }

    // 队列恢复需要区分声明整体不可读与单个旧键已被撤销，前者不能结算任务。
    pub(crate) fn lookup(value: &str) -> io::Result<Option<Self>> {
        Ok(workspaces()?.entry(value).map(|(id, _)| Self(id)))
    }

    // 借用经过一次性校验的键，不根据请求创建任意标识或目录。
    pub(crate) fn from_key(value: &str) -> Option<Self> {
        Self::lookup(value).ok().flatten()
    }

    pub(in crate::server::migoto) fn layout(self) -> io::Result<&'static WorkspaceLayout> {
        workspaces()?.layout(self.key()).ok_or_else(|| invalid("未登记的 Mod 工作区。"))
    }

    pub(in crate::server::migoto) fn check_library_root(self, path: &str) -> io::Result<()> {
        self.layout()?.check_native(path, &crate::server::migoto::artifacts::library()?.removed)
    }
}

// 会话也可能在暂存目录中启动，不能从路径反推任务。只遮蔽声明中的禁用仓。
pub(super) fn disabled_names() -> io::Result<BTreeSet<String>> {
    workspaces()?.0.values().map(|layout| Ok(component_key(layout.names()?.disabled))).collect()
}

#[cfg(test)]
mod tests;
