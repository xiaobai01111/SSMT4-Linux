//! 只投影执行器可用的字段，旧配置的缺省项沿用与界面、恢复模块相同的模板。
use super::{
    RuntimeMode, environment,
    options::{self, Launch, Options},
};
use serde_json::{Map, Value, json};
use std::{io, sync::OnceLock};

// 只缓存通过结构检查的资源。旧档案通过同一模板补齐，缺失或损坏的资源必须向调用方报错。
pub(in crate::server::game_launch) fn defaults() -> io::Result<&'static Value> {
    static DEFAULTS: OnceLock<Value> = OnceLock::new();
    if let Some(value) = DEFAULTS.get() {
        return Ok(value);
    }
    let value = read_defaults()?;
    Ok(DEFAULTS.get_or_init(|| value))
}

pub(super) fn read_defaults() -> io::Result<Value> {
    let value: Value = crate::distribution::runtime("gameRuntimeDefaults.toml")?;
    if !value["mode"].is_string() || !valid_template(&value) {
        return Err(io::Error::other("Runtime/sources.toml 引用的 gameRuntimeDefaults 运行环境模板无效。"));
    }
    Ok(value)
}

// 可持久化字符串只从与编辑器共用的选项集合选取。
pub(super) fn select_option(path: &str, value: &Value) -> io::Result<bool> {
    let form: Value = crate::distribution::runtime("gameRuntimeForm")?;
    let panels = form["panels"].as_array().ok_or_else(invalid)?;
    let fields = panels
        .iter()
        .flat_map(|panel| panel["sections"].as_array().into_iter().flatten())
        .flat_map(|section| section["fields"].as_array().into_iter().flatten());
    let mut matching = fields.filter(|field| field["control"] == "select" && field["path"] == path);
    let row = matching.next().ok_or_else(invalid)?;
    if matching.next().is_some() {
        return Err(invalid());
    }
    Ok(option_values(row)?.iter().any(|option| option["value"] == *value))
}

// 枚举控件必须至少声明一项，每项都使用可持久化字符串。
fn option_values(field: &Value) -> io::Result<&[Value]> {
    let options = field["options"].as_array().ok_or_else(invalid)?;
    if options.is_empty() || options.iter().any(|row| !row["value"].is_string()) {
        return Err(invalid());
    }
    Ok(options)
}

fn valid_template(value: &Value) -> bool {
    match value {
        Value::Object(map) => !map.is_empty() && map.values().all(valid_template),
        _ => scalar(value, value).is_ok(),
    }
}

fn invalid() -> io::Error {
    io::Error::other("已保存的游戏配置无效，请重新保存。")
}

// 模板中的数值用于尺寸、刷新率和帧率，允许小数，最终由对应的工具选项取整。
fn number(n: &serde_json::Number) -> bool {
    n.as_f64().is_some_and(|n| (0.0..=i32::MAX as f64).contains(&n))
}

// 唯一的可编辑列表是环境变量。补齐旧记录的缺省值，保留原始次序。
fn variables(rows: &[Value]) -> io::Result<Value> {
    let row = json!({"key":"","value":""});
    rows.iter().map(|input| fill(&row, Some(input))).collect::<io::Result<Vec<_>>>().map(Value::Array)
}

// 模板决定存储类型，字符串不得截断进程参数，数值沿用运行环境的边界。
fn scalar(default: &Value, value: &Value) -> io::Result<Value> {
    match (default, value) {
        (Value::String(_), Value::String(text)) if !text.contains('\0') => Ok(value.clone()),
        (Value::Number(_), Value::Number(n)) if number(n) => Ok(value.clone()),
        (Value::Bool(_), Value::Bool(_)) => Ok(value.clone()),
        _ => Err(invalid()),
    }
}

// 仅递归模板已知字段。未知偏好保留在用户档案中，不进入本次进程参数。
pub(in crate::server::game_launch) fn fill(default: &Value, input: Option<&Value>) -> io::Result<Value> {
    // 显式 null 不等于字段缺失，避免损坏的设置静默恢复默认值。
    let Some(value) = input else { return Ok(default.clone()) };
    match (default, value) {
        (Value::Object(fields), Value::Object(record)) => {
            let result = fields.iter().map(|(key, fallback)| Ok((key.clone(), fill(fallback, record.get(key))?)));
            Ok(Value::Object(result.collect::<io::Result<Map<_, _>>>()?))
        }
        (Value::Array(_), Value::Array(rows)) => variables(rows),
        _ => scalar(default, value),
    }
}

// 比较检查所依据的保存值时尚未应用渲染器覆盖，切换模式后这些选项可能重新生效。
pub(in crate::server::game_launch) fn checked_runtime(profile: &Value) -> io::Result<Value> {
    let runtime = profile.get("runtime");
    if runtime.is_some_and(|v| !v.is_object()) {
        return Err(invalid());
    }
    // 原生模式只读取声明的公共字段，不依赖兼容层旧档案中未使用的选项是否可用。
    let template = defaults()?;
    match environment::mode(&profile["runtime"])?.protocol() {
        RuntimeMode::Native => {
            let fields = environment::native_fields()?.iter().map(|key| (key.clone(), template[key].clone()));
            fill(&Value::Object(fields.collect()), runtime)
        }
        RuntimeMode::Proton => fill(template, runtime),
        RuntimeMode::Invalid => Err(invalid()),
    }
}

pub(super) fn normalize(profile: &Value, launch: &Launch) -> io::Result<Value> {
    let mut runtime = checked_runtime(profile)?;
    // 只改本次启动快照，不回写用户原有的兼容层设置。
    if launch.force_renderer && environment::mode(&runtime)?.protocol() == RuntimeMode::Proton {
        environment::graphics()?.apply(&launch.migoto_mode.definition().graphics_api, &mut runtime)?;
    }
    // 加载器资源不可读时，旧档案也可能没有可序列化的缺省值。
    let launch = serde_json::to_value(launch)?;
    Ok(json!({"runtime":runtime, "launch":launch}))
}

pub(super) fn read(profile: &Value) -> io::Result<Launch> {
    // 从未保存的游戏没有档案，此时由安装登记提供入口。
    if profile.is_null() {
        return Ok(Options::new(&json!({}))?.launch);
    }
    // 先验证并固定资源模板，避免把资源错误误报为玩家需要重新保存配置。
    options::template()?;
    let launch = Options::new(profile).map_err(|_| invalid())?.launch;
    launch.validate()?;
    Ok(launch)
}
