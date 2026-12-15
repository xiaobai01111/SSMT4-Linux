//! 图形层和架构布局随环境策略一次性校验，声明只能选择独立目录名和普通 DLL。
use crate::server::game_install::manifest::{component_key, validate_path};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    io,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Layout {
    // 根目录按优先级查找。每个根都先检查共享库目录，再检查按架构拆分的旧布局。
    pub roots: Vec<String>,
    pub shared: String,
    pub base: String,
    pub(super) x64: Arch,
    pub(super) x86: Arch,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Arch {
    // 首个别名也是共享布局中的实际子目录，其余名称仅用于识别包内路径段。
    pub aliases: Vec<String>,
    pub lib: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Libraries {
    pub folder: String,
    // 首个文件标识布局，预检时所有必需文件都必须属于同一布局。
    pub required: Vec<String>,
    pub optional: Vec<String>,
    // 存在此表才允许停用时恢复原件。只有缺少同名原件时才使用对应的替代项。
    pub restore: Option<BTreeMap<String, String>>,
}

fn segment(name: &str) -> bool {
    name.is_ascii() && !name.starts_with('.') && !name.contains('/') && validate_path(name).is_ok()
}

fn unique(names: &[String], seen: &mut HashSet<String>) -> bool {
    !names.is_empty() && names.iter().all(|name| segment(name) && seen.insert(component_key(name)))
}

impl Layout {
    fn valid(&self) -> bool {
        // 两种架构的标记和旧布局不能有歧义，否则会把同一源文件分配给不同位数。
        let mut aliases = HashSet::new();
        let directories = [&self.shared, &self.base, &self.x64.lib, &self.x86.lib];
        directories.iter().all(|name| segment(name))
            && !self.x64.lib.eq_ignore_ascii_case(&self.x86.lib)
            && unique(&self.roots, &mut HashSet::new())
            && unique(&self.x64.aliases, &mut aliases)
            && unique(&self.x86.aliases, &mut aliases)
    }

    pub(in crate::server::game_launch::runtime) fn validate<'a>(&self, layers: impl Iterator<Item = &'a Libraries>) -> io::Result<()> {
        let mut folders = HashSet::new();
        if !self.valid() {
            return Err(io::Error::other("图形组件的目录或架构声明无效。"));
        }
        // 两个组件不能同时拥有同一目标目录。
        for layer in layers {
            if !layer.valid() || !folders.insert(component_key(&layer.folder)) {
                return Err(io::Error::other("图形组件的文件、目录或原件声明无效。"));
            }
        }
        Ok(())
    }
}

impl Libraries {
    pub(super) fn dlls(&self) -> impl Iterator<Item = &str> {
        self.required.iter().chain(&self.optional).map(String::as_str)
    }

    fn valid(&self) -> bool {
        let mut seen = HashSet::new();
        let valid = self.dlls().all(|name| segment(name) && component_key(name).ends_with(".dll") && seen.insert(component_key(name)));
        segment(&self.folder) && !self.required.is_empty() && valid && self.valid_restore()
    }

    fn valid_restore(&self) -> bool {
        // 不允许声明中的映射成为读取任意目录或任意外部文件的入口。
        let known = |name: &str| self.dlls().any(|dll| dll == name);
        self.restore.iter().flatten().all(|(from, to)| known(from) && known(to) && from != to)
    }
}
