//! 运行档案标识与宿主执行协议分别解析。模块和执行器来自同一资源注册表。

use super::{Policy, defaults};
use crate::server::{game_launch::profile::RuntimeMode, proton::Kind};
use serde::Deserialize;
use serde_json::Value;
use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
    io,
    sync::OnceLock,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    // 版本约束运行模式和策略的联合格式。
    version: u8,
    default: String,
    // 旧档案未指定 Windows 执行方式时使用声明提供的默认值。
    default_windows_mode: String,
    modules: Vec<String>,
    modes: BTreeMap<String, Mode>,
}

// 一个进程只消费一份完整运行快照，启动过程不会看到混合版本。
struct Registry {
    default: String,
    default_windows_mode: String,
    modules: BTreeMap<String, Policy>,
    modes: BTreeMap<String, Mode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch) struct Mode {
    protocol: Protocol,
    label: String,
    component: Option<String>,
    launcher: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Protocol {
    // 执行协议由宿主实现；资源 ID 可以复用同一协议。
    Native,
    Windows,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("运行模块 gameEnvironments：{message}"))
}

pub(super) fn tool(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.+-".contains(&c))
}

impl Mode {
    // 标签只供展示，真正的执行资格由协议和组件入口校验。
    fn validate(&self, id: &str, executable: &impl Fn(&str) -> bool) -> io::Result<()> {
        if !tool(id) || self.label.trim().is_empty() {
            return Err(invalid("运行模式标识或名称无效"));
        }
        match self.protocol {
            Protocol::Native if self.component.is_none() && self.launcher.is_none() => return Ok(()),
            Protocol::Windows if self.component.as_deref().is_some_and(executable) && self.launcher.as_deref().is_some_and(tool) => {
                return Ok(());
            }
            _ => {}
        }
        Err(invalid(&format!("模式 {id} 的执行组件或宿主工具无效")))
    }

    // 解析当前策略的实际组件身份，不从旧档案字段猜测。
    pub(in crate::server::game_launch) fn component(&self) -> io::Result<Kind> {
        Kind::resolve(self.component.as_deref().ok_or_else(|| invalid("运行模式缺少执行组件"))?)
    }

    // 宿主工具使用事先校验过的单个程序名。
    pub(in crate::server::game_launch) fn launcher(&self) -> io::Result<&str> {
        self.launcher.as_deref().ok_or_else(|| invalid("运行模式缺少宿主工具"))
    }

    // 将资源配置与执行器已有的模式对接。
    pub(in crate::server::game_launch) fn protocol(&self) -> RuntimeMode {
        match self.protocol {
            Protocol::Native => RuntimeMode::Native,
            Protocol::Windows => RuntimeMode::Proton,
        }
    }
}

fn registry() -> io::Result<&'static Registry> {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    let cached = REGISTRY.get();
    if let Some(found) = cached {
        return Ok(found);
    }
    let doc: Document = crate::distribution::runtime("gameEnvironments")?;
    // 每种 Windows 运行方式都需注册实际可执行组件。
    let executable = |id: &str| Kind::resolve(id).is_ok_and(|kind| kind.executable().is_some());
    doc.validate(defaults()?, &executable)?;
    let modules = doc.modules.iter().map(|key| load(key, defaults()?, &executable)).collect::<io::Result<_>>()?;
    Ok(REGISTRY.get_or_init(|| Registry {
        default: doc.default,
        default_windows_mode: doc.default_windows_mode,
        modes: doc.modes,
        modules,
    }))
}

impl Document {
    // 拒绝重复策略和缺少缺省项，避免选择依赖读取顺序。
    fn validate(&self, template: &Value, executable: &impl Fn(&str) -> bool) -> io::Result<()> {
        let modules: HashSet<_> = self.modules.iter().collect();
        if self.version != 1 || !modules.contains(&self.default) || modules.len() != self.modules.len() || modules.len() > 32 {
            return Err(invalid("环境策略缺失、重复或版本不受支持"));
        }
        for (id, mode) in &self.modes {
            mode.validate(id, executable)?;
        }
        let default_windows = self.modes.get(&self.default_windows_mode);
        if default_windows.is_none_or(|mode| mode.protocol() != RuntimeMode::Proton)
            || !template["mode"].as_str().is_some_and(|mode| self.modes.contains_key(mode))
        {
            return Err(invalid("缺少模板或 Windows 入口的默认运行模式"));
        }
        Ok(())
    }
}

// 模块校验错误保留具体资源键，便于修复相应配置。
fn load(key: &str, template: &Value, executable: &impl Fn(&str) -> bool) -> io::Result<(String, Policy)> {
    let policy: Policy = crate::distribution::runtime(key)?;
    policy.validate_with(template, executable).map_err(|error| invalid(&format!("{key}：{error}")))?;
    Ok((key.to_owned(), policy))
}

fn environment_by_name(name: &str) -> io::Result<&'static Policy> {
    let selected = registry()?.modules.get(name);
    selected.ok_or_else(|| invalid(&format!("游戏引用了未声明的环境策略 {name}")))
}

// 正式游戏清单引用逻辑模块时共用注册表校验。
pub(super) fn require_environment(name: &str) -> io::Result<()> {
    environment_by_name(name).map(|_| ())
}

// 本次启动的所有步骤共用同一策略，私有执行器另从已验证的环境 ID 进入作用域。
thread_local! { static ACTIVE: Cell<Option<&'static Policy>> = const { Cell::new(None) }; }

pub(super) fn policy() -> io::Result<&'static Policy> {
    let current = ACTIVE.get();
    current.map_or_else(|| environment_by_name(&registry()?.default), Ok)
}

// 显式选择绑定到当前调用，返回或异常退出都恢复上一层策略。
pub(in crate::server::game_launch) fn scoped<T>(name: Option<&str>, operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let Some(name) = name else { return operation() };
    struct Restore(Option<&'static Policy>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.set(self.0);
        }
    }
    let _restore = Restore(ACTIVE.replace(Some(environment_by_name(name)?)));
    operation()
}

pub(in crate::server::game_launch) fn default_windows_mode() -> io::Result<&'static str> {
    Ok(&registry()?.default_windows_mode)
}

// 显式空值和坏类型不会退回默认运行方式。
pub(in crate::server::game_launch) fn mode(runtime: &Value) -> io::Result<&'static Mode> {
    let id = runtime.get("mode").unwrap_or(&defaults()?["mode"]).as_str().ok_or_else(|| invalid("运行模式应为字符串"))?;
    let selected = registry()?.modes.get(id);
    selected.ok_or_else(|| invalid(&format!("已保存的游戏配置无效：运行模式 {id} 未声明")))
}

// 在线预检解析候选定义，避免读取当前进程已经冻结的注册表。
pub(in crate::server) fn validate_resources() -> io::Result<()> {
    let template = super::super::config::read_defaults()?;
    let components = crate::server::proton::executable_candidates()?;
    let executable = |id: &str| components.contains(id);
    let doc: Document = crate::distribution::runtime("gameEnvironments")?;
    doc.validate(&template, &executable)?;
    for key in &doc.modules {
        load(key, &template, &executable)?;
    }
    Ok(())
}
