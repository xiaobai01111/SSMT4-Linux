//! 启动和预览共用资源仓的环境规则。只向子进程交付结果，保留每一项的来源供日志采集识别。
mod authority;
mod graphics;
mod group;
pub(super) use group::Scope;
mod outputs;
pub(super) mod preview;
mod registry;
mod rule;
pub(in crate::server) use installer::installer;
use registry::policy;
pub(in crate::server) use registry::validate_resources;
pub(super) use registry::{default_windows_mode, mode, scoped};
use rule::Rule;
mod installer;
#[cfg(test)]
mod tests;
mod value;
mod wrappers;
pub(super) use wrappers::launch_wrappers;

use super::config::defaults;
use authority::Authority;
use graphics::Graphics;
pub(super) use graphics::Route;
pub(super) use outputs::{Bridge, Diagnostics};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    io,
};

type Env = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    // 版本约束整个文档，避免新旧宿主对部分规则作出不同解释。
    version: u8,
    // 投影只筛选顶层字段。内层对象保持完整，切换模式不会重写已保存的配置。
    native_fields: Vec<String>,
    authority: Authority,
    // 安装器与游戏进程共用所选游戏的策略，但分别校验传入的目录。
    installer: installer::Installer,
    // 路径别名只引用启动计划中已有的规范路径。
    arguments: BTreeMap<String, Argument>,
    #[serde(default)]
    // 按声明次序解析工具，用户档案只提供标量。
    wrappers: wrappers::Wrappers,
    // 图形条件供计划、目录准备和日志共用，避免三个入口各自推断组件是否启用。
    graphics: Graphics,
    diagnostics: Diagnostics,
    bridge: Bridge,
    groups: Vec<Group>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Argument {
    Game,
    Prefix,
    Runtime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    // 目标标记来自安装回执，允许与运行档案条件、组件启用条件同时约束一组规则。
    target: Option<String>,
    // 缺省条件适用于所有会话，显式选择加载器的规则只在实际启用时执行。
    games: Option<Vec<String>>,
    loaders: Option<Vec<String>>,
    component: Option<String>,
    #[serde(default)]
    when: Vec<Condition>,
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    // path 使用 JSON Pointer，只允许选择本版本运行模板中已存在的标量。
    path: String,
    is: Value,
    #[serde(default)]
    not: bool,
}

// 输入来自同一份只读快照，规则不能查询宿主上未传入的环境或任意文件。
struct Inputs<'a> {
    runtime: &'a Value,
    files: &'a Value,
    target: &'a Value,
    scope: Scope<'a>,
}

fn invalid() -> io::Error {
    io::Error::other("Runtime/sources.toml 中 environment 模块的环境规则、字段或渲染声明无效，请检查资源。")
}

pub(in crate::server) fn require_environment(module: &str) -> io::Result<()> {
    registry::require_environment(module)
}

pub(super) fn graphics() -> io::Result<&'static Graphics> {
    Ok(&policy()?.graphics)
}

pub(super) fn diagnostics() -> io::Result<&'static Diagnostics> {
    Ok(&policy()?.diagnostics)
}

pub(super) fn bridge() -> io::Result<&'static Bridge> {
    Ok(&policy()?.bridge)
}

pub(super) fn authority() -> io::Result<&'static Authority> {
    Ok(&policy()?.authority)
}

pub(in crate::server::game_launch) fn reserved_variable(key: &str) -> io::Result<bool> {
    Ok(authority()?.reserved(key))
}

pub(super) fn native_fields() -> io::Result<&'static [String]> {
    Ok(&policy()?.native_fields)
}

// 资源中的标识符使用可移植的名字，用户手工环境项仍遵守原有的保存校验。
fn valid_name(key: &str) -> bool {
    let mut bytes = key.bytes();
    key.len() <= 128
        && bytes.next().is_some_and(|c| c == b'_' || c.is_ascii_alphabetic())
        && bytes.all(|c| c == b'_' || c.is_ascii_alphanumeric())
}

impl Condition {
    fn valid(&self, template: &Value) -> bool {
        // 不把数字、字符串和布尔值隐式转换，防止拼写错误激活相反逻辑。
        if self.path == "/runtimeProtocol" {
            return matches!(self.is.as_str(), Some("windows" | "native"));
        }
        let Some(value) = template.pointer(&self.path) else { return false };
        (value.is_boolean() && self.is.is_boolean())
            || (value.is_string() && self.is.is_string())
            || (value.is_number() && self.is.is_number())
    }

    fn matches(&self, runtime: &Value) -> bool {
        // 部分旧预检请求只携带已设置的字段。缺失的字段不等于显式关闭。
        let same = match self.path.as_str() {
            "/runtimeProtocol" => self.runtime_protocol(runtime),
            path => runtime.pointer(path) == Some(&self.is),
        };
        same != self.not
    }

    // 比较执行协议可以让若干档案标识共用同一组变量，而不复制旧模式名称。
    fn runtime_protocol(&self, runtime: &Value) -> bool {
        registry::mode(runtime).is_ok_and(|mode| match mode.protocol() {
            super::RuntimeMode::Native => self.is == "native",
            super::RuntimeMode::Proton => self.is == "windows",
            super::RuntimeMode::Invalid => false,
        })
    }
}

impl Policy {
    fn validate_with(&self, template: &Value, executable: &impl Fn(&str) -> bool) -> io::Result<()> {
        if self.version != 1 {
            return Err(invalid());
        }
        self.validate_projection(template)?;
        self.authority.validate()?;
        self.installer.validate(executable)?;
        self.wrappers.validate(template)?;
        self.graphics.validate(template)?;
        self.diagnostics.validate(&self.authority, &self.graphics)?;
        self.bridge.validate(&self.authority)?;
        self.validate_groups(template)
    }

    // 原生投影与兼容层共用同一字段类型，不允许定义另外一套默认值。
    fn validate_projection(&self, template: &Value) -> io::Result<()> {
        let declared = template.as_object().ok_or_else(invalid)?;
        let mut fields = HashSet::new();
        let valid_fields = self.native_fields.iter().all(|key| declared.contains_key(key) && fields.insert(key.as_str()));
        let valid_arguments = self.arguments.keys().all(|key| valid_name(key) && !self.graphics.has_placeholder(key));
        if valid_fields && fields.contains("mode") && valid_arguments && !self.arguments.is_empty() {
            return Ok(());
        }
        Err(invalid())
    }

    // 每个条件须在策略载入时校验，不能等切换图形版本后才第一次报错。
    fn validate_groups(&self, template: &Value) -> io::Result<()> {
        if self.groups.is_empty() {
            return Err(invalid());
        }
        let mut markers = HashSet::new();
        for group in &self.groups {
            if !self.graphics.registered(&group.component) || !group.valid(template) {
                return Err(invalid());
            }
            group.rules.iter().try_for_each(|rule| rule.validate(template, (&self.authority, &self.bridge), &mut markers))?;
        }
        Ok(())
    }

    fn compose(&self, input: &Inputs<'_>, env: &mut Env) -> io::Result<Value> {
        // 先剔除继承的身份和私有控制项。即使原生模式没有新绑定，也不得转发上个会话的身份。
        env.retain(|key, _| !self.authority.reserved(key));
        // 后面的规则可追加前面规则的值，继承值始终来自调用方的快照。
        let mut written = Env::new();
        let mut provenance = json!({});
        for group in &self.groups {
            let active = group.active(input, &self.graphics);
            group.apply(input, active, (env, &mut written, &mut provenance, &self.bridge))?;
        }
        // BTreeMap 让不同环境变量来源具有稳定的记录顺序，未手动声明的继承值不进入记录。
        self.authority.bind(input, &mut written);
        provenance["keys"] = json!(written.keys().collect::<Vec<_>>());
        env.extend(written);
        Ok(provenance)
    }
}

pub(super) fn build((config, target): (&Value, &Value), (files, scope): (&Value, Scope<'_>), mut env: Env) -> io::Result<Value> {
    let input = Inputs { runtime: &config["runtime"], files, target, scope };
    let provenance = policy()?.compose(&input, &mut env)?;
    // Launch::validate 已排除保留键与 NUL。保留手工项的原顺序，允许显式清空，同名最后一项生效。
    let custom = config["launch"]["env"].as_array().into_iter().flatten().filter_map(custom_variable);
    env.extend(custom);
    Ok(json!({"env":env,"envProvenance":provenance}))
}

fn custom_variable(row: &Value) -> Option<(String, String)> {
    let key = row["key"].as_str().filter(|key| !key.is_empty())?;
    Some((key.to_owned(), row["value"].as_str().unwrap_or_default().to_owned()))
}

// 参数预览与展开器使用同一份已注册的占位符集合。
pub(super) fn declared_argument(key: &str) -> io::Result<bool> {
    let policy = policy()?;
    Ok(policy.arguments.contains_key(key) || policy.graphics.has_placeholder(key))
}

pub(super) fn argument_slot(key: &str, (files, game): (&Value, &Value)) -> io::Result<Option<String>> {
    let value = match policy()?.arguments.get(key) {
        Some(Argument::Game) => game,
        Some(Argument::Prefix) => &files["prefix"],
        Some(Argument::Runtime) => &files["proton"],
        None => return Ok(None),
    };
    Ok(value.as_str().map(str::to_owned))
}

pub(super) fn tokens() -> io::Result<Vec<String>> {
    let policy = policy()?;
    let names = policy.arguments.keys().map(String::as_str).chain(policy.graphics.placeholders());
    Ok(std::iter::once("%command%".to_owned()).chain(names.map(|name| format!("${{{name}}}"))).collect())
}
