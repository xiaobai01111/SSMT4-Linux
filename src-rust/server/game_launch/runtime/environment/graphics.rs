//! 同一份声明约束图形组件目录占位符、渲染条件、普通启动参数和固定渲染时的临时设置。
use super::super::graphics::{Layout, Libraries};
use super::{Condition, invalid, valid_name};
use crate::server::migoto::valid_renderer_argument;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::{collections::HashSet, io};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Graphics {
    pub layout: Layout,
    components: Vec<Component>,
    renderers: Vec<Renderer>,
    #[serde(deserialize_with = "conflicts")]
    conflicts: Regex,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Component {
    // 组件标识与文件快照共用，目录占位符沿用现有的启动参数展开机制。
    pub id: String,
    pub label: String,
    pub prefer: String,
    pub file: Option<[String; 2]>,
    // 部分组件停用时必须显式恢复兼容层原件，而非直接跳过准备阶段。
    pub libraries: Libraries,
    placeholder: String,
    when: Vec<Condition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Renderer {
    // 多个加载器可复用同一图形接口的渲染前提，独立管理的文件仍属于各自的加载器。
    #[serde(rename = "graphicsApi")]
    graphics_api: String,
    #[serde(rename = "loaderRequired", default)]
    loader_required: Vec<String>,
    component: Option<String>,
    requirements: Option<Requirements>,
    force: Option<Force>,
    overrides: Vec<Override>,
}

pub(in crate::server::game_launch::runtime) enum Route {
    Direct,
    Loader,
}

// 不满足条件时按入口给出对应的恢复提示，避免在通用引擎中固定组件名和渲染版本。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Requirements {
    direct: String,
    loader: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Force {
    // 字段必须引用布尔开关，参数始终按单个 argv 元素处理。
    path: String,
    argument: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Override {
    path: String,
    value: bool,
}

// 匹配范围限于独立开关名，不把路径、普通参数或等号后的内容当作渲染开关。
fn conflicts<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Regex, D::Error> {
    let names = String::deserialize(deserializer)?;
    RegexBuilder::new(&format!(r"^-{{1,2}}(?:{names})(?:=|$)"))
        .case_insensitive(true)
        .size_limit(256 * 1024)
        .build()
        .map_err(|_| serde::de::Error::custom("无效的渲染参数匹配规则"))
}

impl Graphics {
    pub(super) fn validate(&self, template: &Value) -> io::Result<()> {
        self.layout.validate(self.components.iter().map(|item| &item.libraries))?;
        if self.renderers.is_empty() || self.conflicts.is_match("-") {
            return Err(invalid());
        }
        self.validate_components(template)?;
        self.validate_renderers(template)
    }

    // 配置槽和入口字段共用文件快照。独立组件的路径必须写入不同的槽。
    fn validate_components(&self, template: &Value) -> io::Result<()> {
        let ids: HashSet<_> = self.components.iter().map(|item| &item.id).collect();
        let names: HashSet<_> = self.components.iter().map(|item| &item.placeholder).collect();
        if ids.len() != self.components.len() || names.len() != self.components.len() {
            return Err(invalid());
        }
        let mut slots = HashSet::from(["executable", "cwd", "entryInPrefix", "graphics", "prefix", "proton"]);
        for item in &self.components {
            if !item.valid(template) || !item.claim_slot(&mut slots) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    // 禁止靠声明顺序消除重名歧义。加载器依赖也必须指向本策略的图形组件。
    fn validate_renderers(&self, template: &Value) -> io::Result<()> {
        let mut graphics_apis = HashSet::new();
        for item in &self.renderers {
            if !graphics_apis.insert(&item.graphics_api) || !self.valid_renderer(item, template) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn valid_renderer(&self, renderer: &Renderer, template: &Value) -> bool {
        self.registered(&renderer.component) && self.known_loader_dependencies(renderer) && renderer.valid(template)
    }

    fn known_loader_dependencies(&self, renderer: &Renderer) -> bool {
        let mut ids = HashSet::new();
        renderer.loader_required.iter().all(|id| self.components.iter().any(|item| item.id == *id) && ids.insert(id))
    }

    // 加载器不能在自身登记和桥接表内同时删除渲染策略所需组件。
    pub(in crate::server::game_launch::runtime) fn require_loader_components(
        &self,
        graphics_api: &str,
        required: &[String],
    ) -> io::Result<()> {
        let renderer = self.renderer(graphics_api)?;
        for component in renderer.component.iter().chain(&renderer.loader_required) {
            if !required.contains(component) {
                return Err(io::Error::other(format!("required 缺少渲染器 {graphics_api} 所需组件 {component}。")));
            }
        }
        Ok(())
    }

    // 过期资源和未知图形接口都需要明确拒绝，不推断相邻图形接口的渲染行为。
    pub(in crate::server::game_launch::runtime) fn components(&self) -> &[Component] {
        &self.components
    }

    fn renderer(&self, graphics_api: &str) -> io::Result<&Renderer> {
        self.renderers
            .iter()
            .find(|item| item.graphics_api == graphics_api)
            .ok_or_else(|| io::Error::other("资源未声明所选图形接口的渲染策略。"))
    }

    // 没有关联组件的规则可以独立工作，声明了关联时则必须存在完全匹配的记录。
    pub(super) fn registered(&self, id: &Option<String>) -> bool {
        id.as_ref().is_none_or(|key| self.components.iter().any(|item| item.id == *key))
    }

    pub(in crate::server::game_launch::runtime) fn enabled(&self, id: &Option<String>, runtime: &Value) -> bool {
        id.as_ref().is_none_or(|key| self.components.iter().any(|item| item.id == *key && item.matches(runtime)))
    }

    pub(in crate::server::game_launch::runtime) fn require(&self, graphics_api: &str, runtime: &Value, route: Route) -> io::Result<()> {
        // 检查选择的是本次启用的图形接口。仅仅声明过组件并不代表本次运行已启用它。
        let renderer = self.renderer(graphics_api)?;
        if self.enabled(&renderer.component, runtime) {
            return Ok(());
        }
        let requirements = renderer.requirements.as_ref().ok_or_else(invalid)?;
        let message = match route {
            Route::Direct => &requirements.direct,
            Route::Loader => &requirements.loader,
        };
        Err(io::Error::other(message.to_owned()))
    }

    // 参数编辑器与命令展开共用此集合，顺序由声明提供。
    pub(super) fn placeholders(&self) -> impl Iterator<Item = &str> {
        self.components.iter().map(|item| item.placeholder.as_str())
    }

    pub(super) fn has_placeholder(&self, name: &str) -> bool {
        self.placeholders().any(|key| key == name)
    }

    // 仅向参数展开提供本次实际启用的组件，未参与的组件不能解析到其它目录。
    pub(in crate::server::game_launch::runtime) fn component(&self, key: &str, runtime: &Value) -> Option<&str> {
        self.components.iter().find(|item| item.placeholder == key && item.matches(runtime)).map(|item| item.id.as_str())
    }

    pub(in crate::server::game_launch::runtime) fn apply(&self, graphics_api: &str, runtime: &mut Value) -> io::Result<()> {
        // 覆盖项只允许写到已声明的布尔字段，不能向档案追加路径、命令或任意键。
        for change in &self.renderer(graphics_api)?.overrides {
            let slot = runtime.pointer_mut(&change.path).filter(|v| v.is_boolean()).ok_or_else(invalid)?;
            *slot = Value::Bool(change.value);
        }
        Ok(())
    }

    pub(in crate::server::game_launch::runtime) fn conflicts(&self, argument: &str) -> bool {
        self.conflicts.is_match(argument)
    }

    // 该阶段只计算公共偏好。为具体游戏选择渲染器时，随后应用资源里的精确开关。
    pub(in crate::server::game_launch::runtime) fn forced(&self, runtime: &Value) -> io::Result<Option<&str>> {
        let mut selected = self.renderers.iter().filter_map(|renderer| self.requested_argument(renderer, runtime));
        let first = selected.next();
        if selected.next().is_some() {
            return Err(io::Error::other("多个渲染器同时要求强制启用，请只保留一项。"));
        }
        Ok(first)
    }

    // 保留资源声明的原始单参数，当组件未启用时不向 argv 写入该参数。
    fn requested_argument<'a>(&self, renderer: &'a Renderer, runtime: &Value) -> Option<&'a str> {
        let force = renderer.force.as_ref()?;
        let enabled = runtime.pointer(&force.path) == Some(&Value::Bool(true));
        (enabled && self.enabled(&renderer.component, runtime)).then_some(force.argument.as_str())
    }
}

impl Component {
    fn valid(&self, template: &Value) -> bool {
        let declarations = template[&self.id]["version"].is_string() && template[&self.prefer].is_boolean();
        let names = crate::server::proton::valid_component_id(&self.id) && valid_name(&self.placeholder) && !self.label.is_empty();
        declarations && names && self.valid_fields(template)
    }

    // 条件和配置文件都须引用运行档案已有字段，保证配置与实际控件完整对应。
    fn valid_fields(&self, template: &Value) -> bool {
        let file = self.file.as_ref().is_none_or(|[field, slot]| template[&self.id][field].is_string() && valid_name(slot));
        file && !self.when.is_empty() && self.when.iter().all(|condition| condition.valid(template))
    }

    // 仅处理显式配置槽。没有独立配置文件的组件不占用额外字段。
    fn claim_slot<'a>(&'a self, slots: &mut HashSet<&'a str>) -> bool {
        self.file.as_ref().is_none_or(|[_, slot]| slots.insert(slot))
    }

    pub(in crate::server::game_launch::runtime) fn matches(&self, runtime: &Value) -> bool {
        runtime[&self.id]["version"] != "disabled" && self.permitted(runtime)
    }

    // 停用时可能仍需恢复暂存副本中的原 library 文件。
    pub(in crate::server::game_launch::runtime) fn stage(&self, runtime: &Value) -> bool {
        self.permitted(runtime) && (self.libraries.restore.is_some() || self.matches(runtime))
    }

    fn permitted(&self, runtime: &Value) -> bool {
        self.when.iter().all(|item| item.matches(runtime))
    }
}

impl Renderer {
    fn valid(&self, template: &Value) -> bool {
        let boolean = |path: &str| template.pointer(path).is_some_and(Value::is_boolean);
        let mut seen = HashSet::new();
        // 同一字段只能覆盖一次，方便用户切回自动选择时恢复之前的真实设置。
        !self.graphics_api.is_empty()
            && self.component.is_some() == self.requirements.is_some()
            && self.overrides.iter().all(|item| boolean(&item.path) && seen.insert(&item.path))
            && self.force.as_ref().is_none_or(|force| boolean(&force.path) && valid_renderer_argument(&force.argument))
    }
}
