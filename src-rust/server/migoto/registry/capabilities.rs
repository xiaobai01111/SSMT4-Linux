//! 桥接器格式校验和加载器依赖角色绑定。
use super::{Loader, Protocol, invalid};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::LazyLock,
};

// 只选择宿主已有的执行能力。直接执行与隔离暂存的启动计划形状不同。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BridgeStrategy {
    Direct,
    Mounted,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct BridgeAbi {
    version: u16,
    // 后端标签由随包声明绑定到桥接器的二进制协议。
    backends: BTreeMap<String, BridgeStrategy>,
    // 直接执行会再次验签，不能替换二进制能复核的成员集合。
    pub importer_libraries: Vec<String>,
}

pub(in crate::server::migoto) fn bundled_abi() -> io::Result<&'static BridgeAbi> {
    // 活动 Runtime 即使同时修改加载器的各张表，也不能替换已安装桥接器的格式定义。
    static ABI: LazyLock<io::Result<BridgeAbi>> = LazyLock::new(|| {
        #[derive(Deserialize)]
        struct Distribution {
            bridge_abi: BridgeAbi,
        }
        let document: Distribution = crate::server::filesystem::runtime::release::bundled_policy()?;
        if document.bridge_abi.version != 4 || document.bridge_abi.backends.is_empty() {
            return Err(invalid("随包 Windows 桥接器能力的格式不受支持。"));
        }
        Ok(document.bridge_abi)
    });
    ABI.as_ref().map_err(|error| invalid(format!("无法读取随包 Windows 桥接器能力：{error}")))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BridgeCapability {
    strategy: BridgeStrategy,
    wire_backend: String,
    // 资源的图形接口与协议固定的底层接口须一致，组件可在基础契约上增加。
    graphics_api: String,
    required: Vec<String>,
}

impl BridgeCapability {
    pub(super) fn strategy(&self, id: &str, loader: &Loader) -> io::Result<BridgeStrategy> {
        // 校验发生在进程和暂存计划生成之前，错误包含对应的加载器资源键。
        let mounted = self.strategy == BridgeStrategy::Mounted;
        if mounted != loader.mount.is_some() {
            return Err(invalid(format!("加载器资源 {id} 的暂存声明与桥接执行策略不兼容。")));
        }
        self.validate_wire(id)?;
        if loader.graphics_api != self.graphics_api || self.graphics_api != self.wire_backend {
            return Err(invalid(format!(
                "加载器资源 {id} 的 graphicsApi ({}) 与桥接协议不兼容（需要 {}）。",
                loader.graphics_api, self.wire_backend
            )));
        }
        if let Some(missing) = self.required.iter().find(|name| !loader.required.contains(name)) {
            return Err(invalid(format!("加载器资源 {id} 的 required 缺少桥接协议所需组件 {missing}。")));
        }
        Ok(self.strategy)
    }

    fn validate_wire(&self, id: &str) -> io::Result<()> {
        // TOML v4 将这两个 wire 标签分派到不同的会话形状，资源不能通过改名改变二进制能解码的参数。
        let shape = bundled_abi()?.backends.get(&self.wire_backend);
        if shape != Some(&self.strategy) {
            return Err(invalid(format!("加载器资源 {id} 的 wireBackend ({}) 与 Bridge TOML v4 执行策略不兼容。", self.wire_backend)));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct DependencySpec {
    // 稳定角色独立于证据类型，界面可以调整标题而无需变更下载校验。
    pub role: String,
    pub kind: DependencyKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "kebab-case")]
pub(in crate::server::migoto) enum DependencyKind {
    Core,
    LoaderLibrary,
    ProxyPackage,
    Configuration,
    AddonPackage,
    AddonHost,
    NativeLibraries,
    Compiler,
}

impl DependencyKind {
    // 这是已有执行协议所需证据的类型约束。各加载器的来源和展示角色由资源选取。
    fn protocols(protocol: Protocol) -> &'static [Self] {
        use DependencyKind::*;
        match protocol {
            Protocol::Importer => &[Core, LoaderLibrary],
            Protocol::Proxy => &[ProxyPackage],
            Protocol::Adapter => &[ProxyPackage, Configuration],
            Protocol::Addon => &[Core, AddonPackage, AddonHost],
            Protocol::Native => &[NativeLibraries, Compiler],
        }
    }
}

pub(super) fn valid_dependencies(loader: &Loader, roles: &BTreeMap<String, toml::Value>) -> bool {
    // 不允许一个依赖覆盖另一个角色，也不接受完全未登记的资源角色。
    let required = DependencyKind::protocols(loader.protocol);
    let mut names = BTreeSet::new();
    let mut kinds = BTreeSet::new();
    loader.dependencies.len() == required.len()
        && loader.dependencies.iter().all(|entry| {
            roles.contains_key(&entry.role) && names.insert(&entry.role) && kinds.insert(entry.kind) && required.contains(&entry.kind)
        })
}
