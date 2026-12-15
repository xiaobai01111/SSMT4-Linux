//! 受限暂存布局只能指定阶段将要验证和交付的文件名。
use super::Protocol;
use crate::server::game_install::manifest::{component_key, validate_path};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Mount {
    // 规则只修改游戏进程的环境，由宿主合并继承规则。
    pub overrides: Vec<DllRule>,
    pub legacy: Option<String>,
    // 一个协议只能发布一份布局，模板不能互相引用。
    pub proxy: Option<ProxyLayout>,
    pub native: Option<NativeLayout>,
    pub addon: Option<AddonLayout>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProxyLayout {
    // 三项发布到同一个只读合成视图，需要提前检查占用情况。
    pub library: String,
    pub mods: String,
    pub shaders: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NativeLayout {
    // 顺序对应发行凭据中的三个运行库，目标名可由声明调整。
    pub libraries: [String; 3],
    pub state: String,
    // 配置是会话内相对路径，可从插件数据子目录加载。
    pub configuration: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AddonLayout {
    // 宿主版本下限用于验证手动安装的程序，不替代受管副本的摘要。
    pub host_library: String,
    pub host_config: String,
    pub host_log: String,
    pub minimum_version: [u32; 2],
    pub engine_state: String,
    pub workspace: String,
    pub workspace_key: String,
    pub state: String,
    pub cache: String,
    pub core_config: String,
    pub core: String,
    // 核心发布目录和源文件名分别校验，避免从同名目录读入程序。
    pub core_member: String,
    pub mods: String,
    pub shaders: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DllRule {
    pub names: Vec<String>,
    mode: DllMode,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum DllMode {
    Native,
    NativeThenBuiltin,
}

impl DllRule {
    pub(crate) fn preference(&self) -> &'static str {
        match self.mode {
            DllMode::Native => "n",
            DllMode::NativeThenBuiltin => "n,b",
        }
    }
}

pub(super) fn leaf(name: &str) -> bool {
    // 上层验证 Windows 的保留名，这里额外约束传入暂存命令的单层文件名。
    validate_path(name).is_ok() && name.len() <= 128 && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.+-".contains(&c))
}

impl Mount {
    pub(super) fn valid(&self, protocol: Protocol) -> bool {
        self.layout_valid(protocol) && self.rules_valid()
    }

    // 三种挂载视图有不同的隔离边界。多余或缺失布局都不能进入暂存器。
    fn layout_valid(&self, protocol: Protocol) -> bool {
        match (&self.proxy, &self.native, &self.addon, protocol) {
            (Some(layout), None, None, Protocol::Proxy | Protocol::Adapter) => layout.valid(),
            (None, Some(layout), None, Protocol::Native) => layout.valid(),
            (None, None, Some(layout), Protocol::Addon) => layout.valid(),
            _ => false,
        }
    }

    fn rules_valid(&self) -> bool {
        // 规则大小有限，旧版 DLL 搜索开关只能使用当前桥接器接受的值。
        if self.overrides.is_empty() || self.overrides.len() > 16 {
            return false;
        }
        let mut dlls = BTreeSet::new();
        self.overrides.iter().all(|rule| rule.valid(&mut dlls)) && self.legacy.as_deref().is_none_or(|value| matches!(value, "0" | "1"))
    }
}

impl ProxyLayout {
    fn valid(&self) -> bool {
        [&self.library, &self.mods, &self.shaders].into_iter().all(|name| leaf(name))
    }
}

impl NativeLayout {
    fn valid(&self) -> bool {
        self.libraries.iter().all(|name| leaf(name)) && leaf(&self.state) && validate_path(&self.configuration).is_ok()
    }
}

impl AddonLayout {
    fn valid(&self) -> bool {
        // 项目在各自受限父目录创建。所有外部文件名免去路径解释和 shell 展开。
        let host = [&self.host_library, &self.host_config, &self.host_log, &self.engine_state, &self.state, &self.cache];
        let workspace = [&self.workspace, &self.workspace_key, &self.core_config, &self.core, &self.core_member, &self.mods, &self.shaders];
        host.into_iter().chain(workspace).all(|name| leaf(name))
    }
}

impl DllRule {
    // Wine 以不区分大小写的库名选择绑定，规则中不能重复拥有同一个库。
    fn valid(&self, names: &mut BTreeSet<String>) -> bool {
        !self.names.is_empty() && self.names.iter().all(|name| leaf(name) && !name.contains('.') && names.insert(component_key(name)))
    }
}
