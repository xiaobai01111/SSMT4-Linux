//! 加载器声明校验供启动、资源同步和安装读取复用。
use super::mount::{AddonLayout, NativeLayout, ProxyLayout, leaf};
use super::{DependencySpec, Mount, Protocol, Workspaces, artifacts, invalid};
use crate::server::game_install::manifest::{component_key, valid_id};
use serde::Deserialize;
use std::{collections::BTreeSet, io};

// 每个 ID 拥有独立的收据和工具偏好。多个 ID 可以共享同一个执行协议。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Loader {
    pub protocol: Protocol,
    // 渲染接口和组件依赖独立于文件工作区，多个加载器可复用同一目录。
    pub graphics_api: String,
    pub required: Vec<String>,
    pub(super) workspace: String,
    pub(super) sequence: u16,
    // 工具管理栏可指定独立的库根，且目录仍须归属于登记的工作区。
    library: String,
    pub library_root: String,
    manager: String,
    pub label: String,
    pub source: String,
    pub body_cwd: bool,
    pub direct_only: bool,
    pub argument_field: String,
    pub pin_field: String,
    // 即使暂存还未发生，占用检测也使用同一份实际发布的文件名。
    pub slots: Vec<String>,
    pub config: String,
    pub(in crate::server::migoto) dependencies: Vec<DependencySpec>,
    pub mount: Option<Mount>,
    #[serde(default)]
    pub importers: Option<Vec<String>>,
}

impl Loader {
    // 前端通过对象键索引声明，拒绝可能与原型对象混淆的名称。
    pub(super) fn valid(&self, id: &str, (artifacts, workspaces): (&artifacts::Policy, &Workspaces)) -> bool {
        artifacts.registered_loader(&self.source, self.protocol == Protocol::Native)
            && self.valid_identity(id)
            && self.valid_environment()
            && self.valid_fields(artifacts)
            && self.valid_library(id, workspaces, &artifacts.library.removed)
            && self.importers.as_ref().is_none_or(|list| !list.is_empty() && list.iter().all(|id| valid_id(id)))
    }

    fn valid_environment(&self) -> bool {
        // 兼容组件通过已登记的键解析。重复项会让依赖状态及执行校验歧义。
        let mut names = BTreeSet::new();
        valid_id(&self.graphics_api) && self.required.iter().all(|id| valid_id(id) && names.insert(id))
    }

    fn valid_identity(&self, id: &str) -> bool {
        valid_id(id)
            && !matches!(id, "constructor" | "__proto__" | "prototype")
            && valid_id(&self.source)
            && valid_id(&self.manager)
            && !self.label.trim().is_empty()
    }

    // 只允许引用快照直属字段。槽位必须是叶名称，不允许指向正文之外。
    fn valid_fields(&self, artifacts: &artifacts::Policy) -> bool {
        let field = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric());
        field(&self.argument_field) && field(&self.pin_field) && self.valid_slots(artifacts)
    }

    // 可增加额外的冲突项，不能移除协议实际发布的文件。挂载前通过换行分隔的只读参数复核。
    fn valid_slots(&self, artifacts: &artifacts::Policy) -> bool {
        let mut names = BTreeSet::new();
        if !self.slots.iter().all(|slot| leaf(slot) && names.insert(component_key(slot))) {
            return false;
        }
        self.covers_slots(&names, artifacts)
    }

    fn covers_slots(&self, names: &BTreeSet<String>, artifacts: &artifacts::Policy) -> bool {
        // 挂载所占用的目标和冲突清单必须同时来自该加载器的声明。
        let Some(mount) = &self.mount else { return self.protocol == Protocol::Importer && names.is_empty() };
        if !leaf(&self.config) || !mount.valid(self.protocol) {
            return false;
        }
        let mut published: Vec<&str> = Vec::new();
        if let Some(proxy) = &mount.proxy {
            published.extend([proxy.library.as_str(), &self.config, &proxy.mods, &proxy.shaders]);
        }
        if let Some(native) = &mount.native {
            published.extend(native.libraries.iter().map(String::as_str));
            published.push(artifacts.compiler_library());
        }
        if mount.addon.is_some() {
            let [plugin, _, folder] = &artifacts.addon;
            let session = &artifacts.session;
            published.extend([plugin.as_str(), folder, &session.config, &session.log]);
        }
        let mut seen = BTreeSet::new();
        published.into_iter().all(|name| {
            let key = component_key(name);
            names.contains(&key) && seen.insert(key)
        })
    }

    pub(crate) fn mount(&self) -> io::Result<&Mount> {
        self.mount.as_ref().ok_or_else(|| invalid("加载器资源缺少挂载声明。"))
    }

    pub(crate) fn proxy(&self) -> io::Result<&ProxyLayout> {
        self.mount()?.proxy.as_ref().ok_or_else(|| invalid("加载器资源缺少代理布局声明。"))
    }

    pub(crate) fn native(&self) -> io::Result<&NativeLayout> {
        self.mount()?.native.as_ref().ok_or_else(|| invalid("加载器资源缺少版本库布局声明。"))
    }

    pub(crate) fn addon(&self) -> io::Result<&AddonLayout> {
        self.mount()?.addon.as_ref().ok_or_else(|| invalid("加载器资源缺少插件宿主布局声明。"))
    }

    // 原生库和通用库的目录、禁用仓和保留名不能互相遮蔽。
    fn valid_library(&self, id: &str, workspaces: &Workspaces, removed: &str) -> bool {
        let Some(layout) = workspaces.layout(&self.workspace) else { return false };
        match self.protocol {
            Protocol::Native => {
                workspaces.layout(id).is_none() && self.library == "native" && layout.check_native(&self.library_root, removed).is_ok()
            }
            _ => self.library == "common" && self.library_root.is_empty(),
        }
    }
}
