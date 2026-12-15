//! Mod 工作区只由受信任的运行声明和已核验的任务目录决定。查询不创建目录。
use super::optional;
use crate::server::{game_install::manifest::component_key, task_cache};
use serde::{Deserialize, Serialize};
use std::{fs::File, io};

pub(super) const ROOT: &str = "Mod";
pub(super) const SUFFIX: &str = ".disable";

// 后缀是本地包启停协议的一部分，旧收据和队列也使用相同规则。
pub(super) fn package_leaf(id: &str, enabled: bool) -> String {
    if enabled { id.to_owned() } else { format!("{id}{SUFFIX}") }
}

#[derive(Clone, Copy, Debug, Serialize, Eq, PartialEq)]
pub(crate) struct ModWorkspace(pub(super) &'static str);

impl<'de> Deserialize<'de> for ModWorkspace {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        let id = String::deserialize(decoder)?;
        Self::lookup(&id).map_err(serde::de::Error::custom)?.ok_or_else(|| serde::de::Error::custom("未知的 Mod 工作区。"))
    }
}

impl ModWorkspace {
    // IPC 和下载队列沿用原始声明键，不从目录名称或声明顺序推导编号。
    pub(crate) fn key(self) -> &'static str {
        self.0
    }
}

// 旧版安装与队列回归夹具仍覆盖原先两个工作区。运行代码只能通过登记表取得键。
#[cfg(test)]
#[allow(non_upper_case_globals)]
impl ModWorkspace {
    pub(crate) const Dx11: Self = Self("dx11");
    pub(crate) const Dx12: Self = Self("dx12");
}

impl super::declarations::WorkspaceLayout {
    pub(super) fn active(&self, task: &File, prepare: bool) -> io::Result<Option<File>> {
        // 按任务句柄逐层打开。旧布局与其他渲染模式都不属于本次操作。
        let names = self.names()?;
        let Some(root) = child(task, ROOT, prepare)? else { return Ok(None) };
        let Some(directory) = child(&root, names.group, prepare)? else { return Ok(None) };
        if prepare {
            // 导入器在同一渲染目录下查找着色器，即使用户尚未安装任何包。
            task_cache::child(&directory, names.shaders.as_ref())?;
        }
        child(&directory, names.mods, prepare)
    }
}

pub(super) fn child(parent: &File, name: &str, create: bool) -> io::Result<Option<File>> {
    // 只读查询允许目录不存在，但仍要拒绝链接、跨卷挂载和权限错误。
    if create { task_cache::child(parent, name.as_ref()).map(Some) } else { optional(task_cache::local_child(parent, name.as_ref())) }
}

fn disabled_leaf(leaf: &std::ffi::OsStr, reserved: &std::collections::BTreeSet<String>) -> bool {
    leaf.to_str().is_some_and(|name| reserved.contains(&component_key(name)))
}

// 会话遮蔽禁用仓和误放在启用目录的禁用包，规则与管理页共用名称和后缀。
pub(in crate::server::migoto) fn hidden(mods: &std::path::Path) -> io::Result<Vec<String>> {
    let reserved = super::declarations::disabled_names()?;
    let mut hidden = Vec::new();
    for item in std::fs::read_dir(mods)? {
        let item = item?;
        let name = item.file_name();
        let disabled = disabled_leaf(&name, &reserved);
        if !disabled && !name.to_ascii_lowercase().as_encoded_bytes().ends_with(SUFFIX.as_bytes()) {
            continue;
        }
        // 保留实际大小写供挂载使用，拒绝把链接和特殊文件当作可遮蔽目录。
        let kind = item.file_type()?;
        if kind.is_dir() {
            let name = name.into_string().map_err(invalid_name)?;
            hidden.push(name);
            continue;
        }
        if disabled || !kind.is_file() {
            return Err(super::invalid("禁用 Mod 目录必须为真实目录。"));
        }
    }
    Ok(hidden)
}

fn invalid_name(_: std::ffi::OsString) -> io::Error {
    super::invalid("禁用 Mod 目录名称无效。")
}
