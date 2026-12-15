//! 安装器仅接收两个已验目录和资源声明的宿主进程设置。

use super::{invalid, policy, registry, valid_name};
use crate::server::proton::Kind;
use serde::Deserialize;
use std::{collections::BTreeMap, io, path::Path, process::Command};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server) struct Installer {
    pub launcher: String,
    component: String,
    // 动态路径来自已验证的目录而非启动档案，静态值使用独立的键。
    prefix: String,
    tool: String,
    unset: Vec<String>,
    values: BTreeMap<String, String>,
}

// 安装器读取与当前游戏相同的运行声明。
pub(in crate::server) fn installer() -> io::Result<&'static Installer> {
    let active = policy()?;
    Ok(&active.installer)
}

impl Installer {
    pub(super) fn validate(&self, executable: &impl Fn(&str) -> bool) -> io::Result<()> {
        // 私有通信变量与宿主搜索路径不能参与安装器的声明绑定。
        let dynamic = [&self.prefix, &self.tool];
        let names = dynamic.into_iter().chain(self.values.keys()).chain(&self.unset);
        let distinct = self.prefix != self.tool && dynamic.iter().all(|key| !self.values.contains_key(*key));
        if !distinct
            || !registry::tool(&self.launcher)
            || !executable(&self.component)
            || !names.into_iter().all(|key| valid_name(key) && !super::authority::protected(key))
            || self.values.values().any(|value| value.contains('\0'))
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(in crate::server) fn component(&self) -> io::Result<Kind> {
        Kind::resolve(&self.component).map_err(|error| io::Error::new(error.kind(), format!("安装环境组件不可用：{error}")))
    }

    pub(in crate::server) fn bind(&self, cmd: &mut Command, prefix: &Path, tool: &Path) {
        // 先清除继承值，而后注入由声明绑定的本次安装路径。
        for key in &self.unset {
            cmd.env_remove(key);
        }
        cmd.envs(&self.values).env(&self.prefix, prefix).env(&self.tool, tool);
    }
}
