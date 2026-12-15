//! 启动时固定受信任的加载器目录。游戏清单只引用这里已实现的协议，不授予额外文件权限。
mod capabilities;
mod loader;
mod mount;
use super::{
    artifacts, invalid,
    local_mods::{
        ModWorkspace,
        declarations::{Workspaces, read_workspaces},
    },
};
use crate::server::game_install::manifest::validate_path;
use capabilities::BridgeCapability;
pub(crate) use capabilities::BridgeStrategy;
pub(super) use capabilities::{DependencyKind, DependencySpec, bundled_abi};
use loader::Loader;
pub(crate) use mount::Mount;
use serde::{Deserialize, Serialize, Serializer};
use std::{collections::BTreeMap, io, sync::LazyLock};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "lowercase")]
// 协议只描述宿主已经实现的能力，不从资源读取可执行步骤或表达式。
pub(crate) enum Protocol {
    Importer,
    Proxy,
    Adapter,
    Addon,
    Native,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Layout {
    pub client_depth: usize,
    pub engine_config: String,
    pub legacy_argument: String,
}

#[derive(Deserialize)]
struct Status {
    field: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Policy {
    legacy_proxy: Option<String>,
    legacy_importer: Option<String>,
    statuses: BTreeMap<String, Status>,
    layout: Layout,
    bridge: BTreeMap<Protocol, BridgeCapability>,
    roles: BTreeMap<String, toml::Value>,
}

type Definitions = BTreeMap<String, Loader>;
// 保持资源标识与排序分离。查找时不依赖界面语言或用户选项。
struct Registry {
    entries: Definitions,
    ordered: Vec<String>,
    policy: Policy,
}

// 启动期间保持不变，避免同一个任务在预检和发布间采用两套身份。
static REGISTRY: LazyLock<io::Result<Registry>> = LazyLock::new(read_registry);

fn read_registry() -> io::Result<Registry> {
    use crate::distribution::runtime;
    Registry::checked(runtime("loaders.toml")?, runtime("loaderPolicy.toml")?)
}

// 更新助手需要针对候选内容校验，不能初始化或复用当前进程的登记快照。
pub(in crate::server) fn validate_runtime_declarations() -> io::Result<()> {
    let candidate = read_registry()?;
    for (id, loader) in &candidate.entries {
        // 同一协议允许注册多个加载器，每个加载器都须独立满足发布约束。
        let capability = candidate.policy.bridge.get(&loader.protocol);
        capability.ok_or_else(|| invalid(format!("加载器资源 {id} 的桥接协议没有执行声明。")))?.strategy(id, loader)?;
    }
    Ok(())
}

impl Registry {
    // 整张表校验通过才发布，避免坏条目在设置和启动之间消失。
    // 旧版别名仅在资源声明启用时有效，没有代理的目录也能独立使用。
    fn checked(entries: Definitions, policy: Policy) -> io::Result<Self> {
        if entries.len() > 128 || entries.is_empty() {
            return Err(invalid("加载器清单为空或数量超限。"));
        }
        let resources = (artifacts::read_policy()?, read_workspaces()?);
        Self::validate_layout(&policy, &entries, (&resources.0, &resources.1))?;
        // 收据与档案以稳定键为准。展示顺序由资源指定，不能随键的字典序变化。
        let mut ordered: Vec<_> = entries.keys().cloned().collect();
        ordered.sort_by_key(|key| entries[key].sequence);
        Ok(Self { entries, ordered, policy })
    }

    fn validate_layout(policy: &Policy, entries: &Definitions, resources: (&artifacts::Policy, &Workspaces)) -> io::Result<()> {
        let layout = &policy.layout;
        validate_path(&layout.engine_config)?;
        if layout.client_depth > 12 || !super::valid_renderer_argument(&layout.legacy_argument) {
            return Err(invalid("加载器目录或兼容参数无效。"));
        }
        Self::validate_entries(entries, resources, &policy.roles)?;
        Self::validate_legacy(policy, entries)
    }

    fn validate_entries(
        entries: &Definitions,
        resources: (&artifacts::Policy, &Workspaces),
        roles: &BTreeMap<String, toml::Value>,
    ) -> io::Result<()> {
        let mut protocols = BTreeMap::new();
        for (id, entry) in entries {
            // 同一来源若被当作两种协议，缓存校验与部署将采用不同的解包规则。
            if protocols.insert(&entry.source, entry.protocol).is_some_and(|old| old != entry.protocol) {
                return Err(invalid(format!("加载器来源协议冲突：{}", entry.source)));
            }
            if !entry.valid(id, resources) || !capabilities::valid_dependencies(entry, roles) {
                return Err(invalid(format!("加载器声明无效：{id}")));
            }
        }
        Ok(())
    }

    fn validate_legacy(policy: &Policy, entries: &Definitions) -> io::Result<()> {
        // 历史记录可能在没有显式来源的情况下指定代理协议。
        if let Some(proxy) = policy.legacy_proxy.as_deref()
            && !entries.values().any(|e| e.protocol == Protocol::Proxy && e.source == proxy)
        {
            return Err(invalid("兼容模式引用了未声明的代理来源。"));
        }
        Ok(())
    }

    // 仅返回宿主自己持有的登记项，不把请求中的字符串作为文件系统路径。
    fn mode(&'static self, name: &str) -> Option<MigotoMode> {
        let (id, loader) = self.entries.get_key_value(name)?;
        let capability = self.policy.bridge.get(&loader.protocol);
        Some(MigotoMode { id, loader, capability })
    }

    fn modes(&'static self) -> impl Iterator<Item = MigotoMode> {
        // ordered 只包含校验通过的键，不再按当前环境或用户偏好筛选。
        self.ordered.iter().filter_map(|id| self.mode(id))
    }
}

// 让错误带上原始声明路径，便于用户恢复缺失或损坏的安装文件。
fn registry() -> io::Result<&'static Registry> {
    REGISTRY.as_ref().map_err(|e| invalid(e.to_string()))
}

pub(super) fn validate() -> io::Result<()> {
    registry().map(drop)
}

pub(crate) fn layout() -> io::Result<&'static Layout> {
    Ok(&registry()?.policy.layout)
}

// 技术状态只能展示，绝不据此取得运行资格。
pub(super) fn status(id: &str, field: &str) -> bool {
    registry().is_ok_and(|r| r.policy.statuses.get(id).is_some_and(|s| s.field == field))
}

// 无显式来源的旧版清单也必须使用资源登记中的受保护来源。
pub(super) fn legacy_proxy() -> io::Result<&'static str> {
    registry()?.policy.legacy_proxy.as_deref().ok_or_else(|| invalid("旧版清单缺少代理来源声明。"))
}

// 旧直启收据只识别任务号，此声明固定它们的 UI 入口及预检默认值。
pub(super) fn legacy_importer() -> io::Result<MigotoMode> {
    let registry = registry()?;
    let mode = registry.policy.legacy_importer.as_deref().and_then(|id| registry.mode(id));
    mode.filter(|entry| entry.protocol() == Protocol::Importer).ok_or_else(|| invalid("资源未登记旧版导入器部署入口。"))
}

pub(super) fn package(id: &str, protocol: Protocol) -> bool {
    registry().is_ok_and(|r| r.entries.values().any(|l| l.protocol == protocol && l.source == id))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MigotoMode {
    id: &'static str,
    loader: &'static Loader,
    capability: Option<&'static BridgeCapability>,
}

// 存档和并发检查使用稳定的标识，资源中的描述性字段不参与比较。
impl PartialEq for MigotoMode {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for MigotoMode {}

impl MigotoMode {
    pub(super) fn all() -> impl Iterator<Item = Self> {
        registry().into_iter().flat_map(Registry::modes)
    }

    // 兼容旧版导入器独占的任务根，其余协议各占一个可撤销的目录。
    pub(super) fn slotted() -> io::Result<impl Iterator<Item = Self>> {
        Ok(registry()?.modes().filter(|mode| mode.protocol() != Protocol::Importer))
    }

    pub(crate) fn for_protocol(protocol: Protocol) -> io::Result<Self> {
        registry()?.modes().find(|mode| mode.protocol() == protocol).ok_or_else(|| invalid("资源未登记所需加载器协议。"))
    }

    // 只有完整登记的模式才能构造，任何未登记的用户字符串都不能参与路径拼接。
    pub(crate) fn definition(self) -> &'static Loader {
        self.loader
    }

    pub(crate) fn folder(self) -> &'static str {
        self.id
    }

    pub(crate) fn bridge_strategy(self) -> io::Result<BridgeStrategy> {
        self.capability.ok_or_else(|| invalid(format!("加载器资源 {} 的桥接协议没有执行声明。", self.id)))?.strategy(self.id, self.loader)
    }

    pub(crate) fn protocol(self) -> Protocol {
        self.loader.protocol
    }

    pub(crate) fn workspace(self) -> ModWorkspace {
        ModWorkspace::declared(&self.loader.workspace)
    }
}

impl Serialize for MigotoMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id)
    }
}

// 对象、数组和未知键都不能代替合法模式字符串。
impl<'de> Deserialize<'de> for MigotoMode {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        String::deserialize(input)?.try_into().map_err(serde::de::Error::custom)
    }
}

impl TryFrom<String> for MigotoMode {
    type Error = String;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        registry().map_err(|e| e.to_string())?.mode(&id).ok_or_else(|| "未知的 3DMigoto 运行模式。".into())
    }
}

#[cfg(test)]
mod tests;
