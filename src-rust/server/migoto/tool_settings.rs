//! 工具偏好按游戏与加载器隔离，预览、保存和启动均使用同一份受限字段声明。
mod paths;
mod render;
#[cfg(test)]
mod tests;

use super::{MigotoMode, Protocol, invalid};
use crate::server::game_install::manifest::valid_id;
pub(crate) use paths::{Paths, paths, valid_path};
pub(crate) use render::{Sections, content, overrides};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    io,
    sync::LazyLock,
};

type GameTools = BTreeMap<String, Value>;
// 读写协议的双层索引保持不变。去掉编译期工具名之后，校验使用同一次启动的注册表。
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct ToolSettings(BTreeMap<String, GameTools>);

// 各协议可以复用字段与配置渲染规则。界面标签和导航入口没有执行语义。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declarations {
    tools: Vec<Tool>,
}

#[derive(Deserialize)]
struct Tool {
    protocols: Vec<Protocol>,
    fields: Vec<Field>,
    preview: Vec<render::Row>,
    newline: Option<render::Newline>,
}

#[derive(Deserialize)]
struct Field {
    key: String,
    #[serde(rename = "type")]
    kind: Kind,
    default: Option<Value>,
    suffix: Option<String>,
    access: Option<paths::Permission>,
    subject: Option<String>,
    #[serde(default)]
    options: Vec<Choice>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Toggle,
    Select,
    File,
    Directory,
}

#[derive(Deserialize)]
struct Choice {
    value: Value,
}

impl Choice {
    // 选项 ID 和译文仅供表单使用，进入宿主的只有原始标量。
    fn valid(&self) -> bool {
        self.value.is_boolean() || self.value.is_number() || self.value.as_str().is_some_and(render::token)
    }
}

// 数字和布尔保持原始类型，不能把字符串 "false" 当成关闭，也不能把零当成未分配。
impl Field {
    fn accepts(&self, value: &Value) -> bool {
        match self.kind {
            Kind::Toggle => value.is_boolean(),
            Kind::Select => self.options.iter().any(|item| item.value == *value),
            Kind::File | Kind::Directory => value.as_str().is_some_and(|path| self.accepts_path(path)),
        }
    }

    fn valid_choices(&self) -> bool {
        // 值映射使用单个字符串索引，避免同名但不同类型的两个选项互相覆盖。
        let mut seen = HashSet::new();
        !self.options.is_empty() && self.options.iter().all(|choice| choice.valid() && seen.insert(render::scalar(&choice.value)))
    }

    // 只有目录可以请求访问检查，不能用普通选项读取任意目录。
    fn valid_access(&self) -> bool {
        self.access.is_none() || self.kind == Kind::Directory
    }

    fn valid(&self) -> bool {
        let shape = match self.kind {
            Kind::Select => self.valid_choices(),
            Kind::Toggle => self.default.is_some(),
            Kind::File | Kind::Directory => self.valid_path_declaration(),
        };
        shape && self.valid_access() && render::name(&self.key) && self.default.as_ref().is_none_or(|value| self.accepts(value))
    }

    fn validate(&self, value: Option<&Value>) -> io::Result<()> {
        // 只有明确允许继承的选项可以缺省，不能悄悄补全损坏的用户档案。
        if value.map_or_else(|| self.default.is_none(), |v| self.accepts(v)) {
            return Ok(());
        }
        Err(invalid(format!("工具选项 {} 缺失或无效。", self.key)))
    }
}

impl Tool {
    // 声明在第一次读入时整体检查。禁止在预览和实际执行间按用户输入切换另一张表。
    fn check(&self) -> io::Result<()> {
        let mut keys = HashSet::new();
        for field in &self.fields {
            if !keys.insert(&field.key) || !field.valid() {
                return Err(invalid(format!("工具字段 {} 无效或重复。", field.key)));
            }
        }
        self.check_rows()
    }

    fn validate(&self, input: &Value) -> io::Result<()> {
        let fields = input.as_object().ok_or_else(|| invalid("工具选项必须是对象。"))?;
        // 每个已登记字段最多命中一次，全部命中数也必须覆盖输入对象。
        let mut accepted = 0;
        for field in &self.fields {
            let value = fields.get(&field.key);
            field.validate(value)?;
            accepted += usize::from(value.is_some());
        }
        // 只处理资源声明的有限字段，原始对象不会作为配置正文直接写入磁盘。
        if fields.len() != accepted {
            return Err(invalid("未登记的工具配置字段。"));
        }
        Ok(())
    }
}

// 每个协议必须唯一解析到一组字段。不可依赖同名条目的声明顺序。
// 更新校验与已安装模块共用同一套字段及协议约束。
pub(super) fn validate_declarations() -> io::Result<()> {
    declarations().map(drop)
}

fn declarations() -> io::Result<Vec<Tool>> {
    let Declarations { tools } = crate::distribution::runtime("toolSettings.toml")?;
    let mut registered = Vec::new();
    for tool in &tools {
        tool.check()?;
    }
    for protocol in tools.iter().flat_map(|tool| &tool.protocols) {
        if registered.contains(protocol) {
            return Err(invalid("重复的工具配置声明。"));
        }
        registered.push(*protocol);
    }
    Ok(tools)
}

// 只有受信任的资源根能提供本次启动的工具定义，游戏档案仅提供字段值。
fn tool(protocol: Protocol) -> io::Result<&'static Tool> {
    static TOOLS: LazyLock<io::Result<Vec<Tool>>> = LazyLock::new(declarations);
    let tools = TOOLS.as_ref().map_err(|cause| invalid(format!("无法读取工具配置声明：{cause}")))?;
    tools.iter().find(|t| t.protocols.contains(&protocol)).ok_or_else(|| invalid("未登记的工具配置。"))
}

impl ToolSettings {
    // 空集合从存档省略，旧档案与恢复默认值后的结构相同。
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    // 恢复旧档案和用户手动保存均走该入口，不能通过绕开表单提交未登记加载器。
    pub(super) fn validate(&self) -> io::Result<()> {
        for (game, tools) in &self.0 {
            if !valid_id(game) {
                return Err(invalid("第三方工具配置的游戏标识无效。"));
            }
            for (id, value) in tools {
                let mode = MigotoMode::try_from(id.clone()).map_err(invalid)?;
                tool(mode.protocol())?.validate(value)?;
            }
        }
        Ok(())
    }

    // 预检与启动共用同一选择逻辑。未选中的工具及其本地路径不会进入工作器。
    pub(crate) fn selected(&self, game: &str, mode: MigotoMode) -> Option<Value> {
        let selected = self.0.get(game)?.get(mode.folder())?;
        Some(selected.clone())
    }
}
