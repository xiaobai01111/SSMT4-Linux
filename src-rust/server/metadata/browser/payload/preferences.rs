//! Mod 偏好按保存格式校验，并区分原值缺失和前端展示时补齐的默认值。
//! 只有字段、数目和值类型都符合协议才可作可信恢复载荷。
use super::{bad_record, object};
use serde_json::Value;
use std::io;

// 枚举值必须与桌面 Mod 持久化协议相同；未知扩展不能按默认值接受。
const ENUMS: [(&str, &[&str]); 4] = [
    ("defaultFilter", &["all", "enabled", "disabled"]),
    ("localSort", &["name", "status"]),
    ("defaultRemoteSource", &["gamebanana", "github"]),
    ("defaultRemoteSort", &["latest", "downloads", "likes"]),
];
// 五个开关必须显式存在，即使当前 UI 能推导出同样的默认状态。
const FLAGS: [&str; 5] = ["showModDetails", "autoEnableOnImport", "confirmBatchDisable", "autoEnableRemoteInstall", "organizeByCategory"];

pub(super) fn validate(value: &Value, envelope_fields: usize) -> io::Result<()> {
    let preferences = &value["preferences"];
    let fields = object(preferences)?;
    if envelope_fields != 2 || fields.len() != ENUMS.len() + FLAGS.len() {
        return Err(bad_record());
    }
    validate_enums(preferences)?;
    validate_flags(preferences)
}

// 避免使用界面的兼容枚举或别名转换，保留已验证的原值。
fn validate_enums(preferences: &Value) -> io::Result<()> {
    for (key, allowed) in ENUMS {
        let candidate = preferences[key].as_str();
        if !candidate.is_some_and(|text| allowed.contains(&text)) {
            return Err(bad_record());
        }
    }
    Ok(())
}

// 即使类型可被 JS 强制转换，也不接受字符串或数字形式的开关。
fn validate_flags(preferences: &Value) -> io::Result<()> {
    for key in FLAGS {
        if !preferences[key].is_boolean() {
            return Err(bad_record());
        }
    }
    Ok(())
}
