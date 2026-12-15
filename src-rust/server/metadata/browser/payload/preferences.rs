//! 同一个运行声明提供首次使用的默认值及旧档案的有效选项。
use super::{bad_record, object};
use crate::server::filesystem::{runtime, runtime::bundled_runtime};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, io};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    defaults: Map<String, Value>,
    options: BTreeMap<String, Vec<String>>,
}

impl Policy {
    fn load() -> io::Result<Self> {
        let policy: Self = runtime("modPreferences")?;
        if !policy.has_settings() || !policy.consistent() {
            return Err(io::Error::other("modPreferences 的默认值与选项声明不匹配"));
        }
        Ok(policy)
    }

    // 布尔型默认值会直接用于导入操作，且旧记录由同一控制字段保护。
    fn has_settings(&self) -> bool {
        let import_enabled = self.defaults.get("autoEnableOnImport");
        import_enabled.is_some_and(Value::is_boolean)
    }

    // 每个默认值本身也是合法存储值，枚举配置必须引用对应字段。
    fn consistent(&self) -> bool {
        self.options.keys().all(|key| self.string_default(key)) && self.defaults.iter().all(|(key, value)| self.accepts(key, value))
    }

    fn string_default(&self, key: &str) -> bool {
        let default = self.defaults.get(key);
        default.is_some_and(Value::is_string)
    }

    // 字符串字段只有显式登记的可保存值，缺失值不会被回填为默认值。
    fn accepts(&self, key: &str, value: &Value) -> bool {
        let default = self.defaults.get(key);
        match default {
            Some(Value::Bool(_)) => value.is_boolean(),
            Some(Value::String(_)) => self.option_selected(key, value),
            _ => false,
        }
    }

    fn option_selected(&self, key: &str, value: &Value) -> bool {
        let options = self.options.get(key);
        options.zip(value.as_str()).is_some_and(|(items, text)| items.iter().any(|item| item == text))
    }
}

pub(in crate::server::metadata::browser) fn defaults() -> io::Result<Value> {
    Ok(Value::Object(Policy::load()?.defaults))
}

// 档案恢复必须核对原记录的字段集，不按界面草稿规则补齐。
pub(super) fn validate(value: &Value, envelope_fields: usize) -> io::Result<()> {
    let policy = Policy::load()?;
    let fields = object(&value["preferences"])?;
    if envelope_fields != 2 || fields.len() != policy.defaults.len() || !fields.iter().all(|(key, value)| policy.accepts(key, value)) {
        return Err(bad_record());
    }
    Ok(())
}

// 运行声明可调整默认值，已有记录的格式与选项需要跨版本保留。
pub(in crate::server) fn validate_runtime_preferences() -> io::Result<()> {
    let candidate = Policy::load()?;
    let bundled: Policy = bundled_runtime("modPreferences")?;
    if !candidate.preserves(&bundled) {
        return Err(io::Error::other("modPreferences 与随包偏好记录的格式不兼容"));
    }
    Ok(())
}

impl Policy {
    // 允许修改每个字段的默认选择，既有记录仍按原字段数量读取。
    fn preserves(&self, existing: &Self) -> bool {
        self.defaults.len() == existing.defaults.len()
            && existing.defaults.iter().all(|(key, value)| self.accepts(key, value))
            && existing.options.iter().all(|(key, items)| self.retains_options(key, items))
    }

    // 至少保留随包可保存的枚举项，避免旧档案因资源同步变成不可用。
    fn retains_options(&self, key: &str, existing: &[String]) -> bool {
        let choices = self.options.get(key);
        choices.is_some_and(|available| existing.iter().all(|value| available.contains(value)))
    }
}
