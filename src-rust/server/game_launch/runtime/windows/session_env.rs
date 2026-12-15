//! 合成最终兼容层命令的加载器环境、DLL 优先级和会话路径。
mod paths;
use super::{MigotoMode, environment};
use crate::server::migoto::registry::Mount;
use paths::SessionPaths;
use serde_json::{Map, Value, json};
use std::io;

// Wine 允许将多个 DLL 写在一条规则中。只接管当前代理需要的名字。
fn keep_rule(rule: &str, owned: &[&str]) -> Option<String> {
    let (names, setting) = rule.split_once('=')?;
    let names = names
        .split(',')
        .filter(|name| {
            let name = name.trim().to_ascii_lowercase();
            let name = name.strip_prefix('*').map_or(name.as_str(), |value| value);
            let name = name.strip_suffix(".dll").map_or(name, |value| value);
            !owned.iter().any(|entry| entry.eq_ignore_ascii_case(name))
        })
        .collect::<Vec<_>>();
    (!names.is_empty()).then(|| format!("{}={setting}", names.join(",")))
}

// 只继承本阶段需要合并的变量，避免覆盖随后暂存的运行工具路径。
pub(in crate::server::game_launch::runtime) fn inherited_bridge_environment(env: &Value, keys: &environment::Bridge) -> Value {
    Value::Object(
        [&keys.overrides, &keys.read, &keys.write]
            .into_iter()
            .filter_map(|key| {
                let value = env.get(key)?;
                Some((key.clone(), value.clone()))
            })
            .collect(),
    )
}

// 只对最终游戏命令应用 DLL 选择，注册表进程和用户脚本沿用基础环境。
pub(in crate::server::game_launch::runtime) fn dx12_environment(input: &Value, mode: MigotoMode) -> io::Result<Value> {
    let keys = environment::bridge()?;
    game_environment(input, keys, mode)
}

fn game_environment(input: &Value, keys: &environment::Bridge, mode: MigotoMode) -> io::Result<Value> {
    let paths = SessionPaths::new(&input["paths"]);
    let mut env = input["env"].as_object().cloned().ok_or_else(|| io::Error::other("游戏环境无效。"))?;
    let mount = mode.definition().mount()?;
    // 手动安装的插件沿用用户自己的 DLL 规则。
    if paths.use_declared_overrides() {
        dll_environment(&mut env, keys, mount);
    }
    paths.apply(&mut env, keys, mount)?;
    Ok(Value::Object(env))
}

// 已有规则顺序影响 Wine 的选择，过滤时不重新排序。
fn retained_rules(source: Option<&str>, owned: &[&str]) -> Vec<String> {
    source.into_iter().flat_map(|value| value.split(';')).filter_map(|rule| keep_rule(rule, owned)).collect()
}

fn dll_environment(env: &mut Map<String, Value>, keys: &environment::Bridge, mount: &Mount) {
    let owned: Vec<_> = mount.overrides.iter().flat_map(|rule| rule.names.iter().map(String::as_str)).collect();
    let mut rules = retained_rules(env.get(&keys.overrides).and_then(Value::as_str), &owned);
    rules.extend(mount.overrides.iter().map(|rule| format!("{}={}", rule.names.join(","), rule.preference())));
    if let Some(value) = &mount.legacy {
        env.insert(keys.legacy.clone(), json!(value));
    }
    env.insert(keys.overrides.clone(), json!(rules.join(";")));
}

#[cfg(test)]
mod tests;
