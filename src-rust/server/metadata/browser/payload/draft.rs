//! 旧游戏草稿是浏览器私有状态；只验证可识别字段，不提升为启动配置。
//! 已脱敏的载荷可声明需要重配的角色，不能携带被剔除的原值。
//! 稀疏草稿合法；一旦某字段存在就必须符合其类型和业务约束。
use super::{
    bad_record,
    credentials::{command_secret, credential_key, has_auth_url},
    object, text,
};
use serde_json::{Map, Value, json};
use std::{io, sync::LazyLock};

// 默认值文件仅提供现有运行时字段的形状，不向不完整的草稿补写默认值。
static DRAFT_SHAPE: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "info": {"configName":"","displayName":"","icon":"","cover":"","backgroundType":"","image":"","video":"","fit":"","loop":true,"muted":true},
        "launch": {"executable":"","args":"","cwd":"","preScript":"","postScript":"","prefix":"","systemPicker":true,"migotoEnabled":false,"migotoMode":"dx11","env":[]},
        "runtime": serde_json::from_str::<Value>(include_str!("../../../../../electron/shared/game-runtime-defaults.json")).expect("runtime schema")
    })
});

/// 已保存草稿与回读使用同一形状，未知字段不被静默丢弃。
pub(super) fn validate(value: &Value, fields: &Map<String, Value>) -> io::Result<()> {
    if fields.keys().any(|key| !matches!(key.as_str(), "formatVersion" | "draft" | "needsConfiguration")) {
        return Err(bad_record());
    }
    let configuration = fields.get("needsConfiguration");
    if let Some(roles) = configuration {
        validate_configuration(roles)?;
    }
    validate_object(&value["draft"], &DRAFT_SHAPE, "")?;
    validate_info(&value["draft"]["info"])
}

// 提示列表保持顺序和唯一性，且只能使用预先定义的字段角色。
fn validate_configuration(roles: &Value) -> io::Result<()> {
    let roles = roles.as_array().filter(|roles| !roles.is_empty()).ok_or_else(bad_record)?;
    let mut previous = "";
    for role in roles {
        let role = text(role)?;
        if role <= previous || !matches!(role, "arguments" | "environment" | "fields") {
            return Err(bad_record());
        }
        previous = role;
    }
    Ok(())
}

// 展示方式是固定枚举，不接受 CSS 字符串或自动回退的显示值。
fn validate_info(info: &Value) -> io::Result<()> {
    let background = info.get("backgroundType");
    let fit = info.get("fit");
    if background.is_some_and(|v| !matches!(v.as_str(), Some("image" | "video")))
        || fit.is_some_and(|v| !matches!(v.as_str(), Some("cover" | "contain" | "fill")))
    {
        return Err(bad_record());
    }
    Ok(())
}

// 仅在形状声明为对象的位置递归，未知键进入失败分支。
fn validate_object(value: &Value, shape: &Value, scope: &str) -> io::Result<()> {
    for (key, value) in object(value)? {
        DraftField { key, scope, shape: &shape[key] }.validate(value)?;
    }
    Ok(())
}

// 检查脚本和参数需要知道所属作用域；同名的展示字段不是命令行。
struct DraftField<'a> {
    key: &'a str,
    scope: &'a str,
    shape: &'a Value,
}

impl DraftField<'_> {
    fn validate(&self, value: &Value) -> io::Result<()> {
        match self.shape {
            Value::String(_) => self.validate_text(value),
            Value::Bool(_) if value.is_boolean() => Ok(()),
            Value::Number(_) if value.as_f64().is_some_and(nonnegative) => Ok(()),
            Value::Object(_) => validate_object(value, self.shape, self.key),
            Value::Array(_) => validate_env(value),
            _ => Err(bad_record()),
        }
    }

    // 普通文本里的认证 URL 也需要拦截；命令参数规则仅在启动域使用。
    fn validate_text(&self, value: &Value) -> io::Result<()> {
        let value = text(value)?;
        if self.scope == "launch" && self.key == "migotoMode" && !matches!(value, "dx11" | "dx12" | "zzmidx12" | "wwmi-dx12") {
            return Err(bad_record());
        }
        let command = self.scope == "launch" && matches!(self.key, "args" | "preScript" | "postScript");
        if has_auth_url(value) || (command && command_secret(value)) {
            return Err(bad_record());
        }
        Ok(())
    }
}

fn nonnegative(value: f64) -> bool {
    value >= 0.
}

// 数组仅允许形状中已声明的环境变量项，原值不能靠占位符变成合法记录。
fn validate_env(value: &Value) -> io::Result<()> {
    for row in value.as_array().ok_or_else(bad_record)? {
        validate_env_row(row)?;
    }
    Ok(())
}

// 键和值必须同在，拒绝含附加字段的结构化环境变量。
fn validate_env_row(row: &Value) -> io::Result<()> {
    if object(row)?.len() != 2 || credential_key(text(&row["key"])?) || has_auth_url(text(&row["value"])?) {
        return Err(bad_record());
    }
    Ok(())
}
