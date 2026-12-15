//! 快捷操作只提交预期的启动输入和要改变的字段，不接收整份替换档案。

use super::{Options, ProfileWrite, RuntimeMode, current, runtime, with_legacy, write_lock};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::io;

struct Patch {
    expected: Value,
    launch: Map<String, Value>,
}

fn invalid() -> io::Error {
    io::Error::other("游戏配置局部修改请求无效。")
}

impl TryFrom<Value> for Patch {
    type Error = io::Error;

    fn try_from(mut request: Value) -> io::Result<Self> {
        // 预期快照只用于验证，不允许以其内容初始化新档案。
        let fields = request.as_object_mut().ok_or_else(invalid)?;
        let expected = fields.remove("expected").ok_or_else(invalid)?;
        if !expected["launch"].is_object() || !expected["runtime"].is_object() || fields.len() != 1 {
            return Err(invalid());
        }
        // 字段类型和模式枚举与整份提交一致，省略和显式 null 不能混用。
        Options::new(&request)?;
        let Value::Object(launch) = request["launch"].take() else { return Err(invalid()) };
        validate_fields(&launch)?;
        Ok(Self { expected, launch })
    }
}

// 启用时只允许附带已检查的模式。强制渲染器另行保存，关闭时只改变开关。
fn validate_fields(launch: &Map<String, Value>) -> io::Result<()> {
    if launch.is_empty() || launch.keys().any(|key| !matches!(key.as_str(), "migotoMode" | "migotoEnabled" | "forceRenderer")) {
        return Err(invalid());
    }
    let allowed = match launch.get("migotoEnabled") {
        Some(Value::Bool(false)) => launch.len() == 1,
        Some(Value::Bool(true)) => !launch.contains_key("forceRenderer"),
        _ => true,
    };
    if !allowed {
        return Err(invalid());
    }
    Ok(())
}

impl Patch {
    fn matches(&self, current: &Value) -> io::Result<bool> {
        let base = Options::new(&self.expected)?.launch;
        let latest = Options::new(current)?.launch;
        // 启用时检查依赖整组启动参数和运行环境。模板投影允许老档案缺省字段，也不比较封面等显示信息。
        if self.launch.get("migotoEnabled") == Some(&Value::Bool(true)) {
            return Ok(RuntimeMode::from_profile(current) == RuntimeMode::Proton
                && base == latest
                && runtime::checked_runtime(&self.expected)? == runtime::checked_runtime(current)?);
        }
        // 关闭只改开关，即使已转为原生模式也要允许撤销旧部署。模式修改仅在关闭时可用。
        let disabling = self.launch.contains_key("migotoEnabled");
        let editable = !latest.migoto_enabled && RuntimeMode::from_profile(current) == RuntimeMode::Proton;
        let switches = |launch: &super::super::options::Launch| (launch.migoto_enabled, launch.migoto_mode, launch.force_renderer);
        Ok((disabling || editable) && switches(&base) == switches(&latest))
    }
}

pub(in crate::server::game_launch) fn patch(db: &Connection, id: &str, request: Value) -> io::Result<Value> {
    let change = Patch::try_from(request)?;
    let mut reply = Value::Null;
    with_legacy(db, id, |legacy| {
        let tx = write_lock(db)?;
        let mut profile = current(&tx, id, legacy)?.unwrap_or_else(|| json!({}));
        let conflict = !change.matches(&profile)?;
        if !conflict {
            // 在原始对象上更新白名单字段，保留当前版本无法识别的扩展内容。
            let launch = profile.as_object_mut().ok_or_else(invalid)?.entry("launch").or_insert_with(|| json!({}));
            launch.as_object_mut().ok_or_else(invalid)?.extend(change.launch);
            ProfileWrite::persist((tx, id), &profile, legacy)?;
        }
        // 冲突回执直接携带本次事务的快照，无须前端再次读库。
        reply = json!({"profile":profile, "conflict":conflict});
        Ok(!conflict)
    })?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{
        database::Database,
        game_launch::profile::{save, stored},
    };

    #[test]
    fn concurrent_profile_saves_keep_unrelated_fields_and_reject_changed_inputs() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("game.sqlite3");
        let reader = Database::open_at(&path)?;
        let writer = Database::open_at(&path)?;
        let first = reader.read_connection()?;
        let second = writer.read_connection()?;
        first.execute("INSERT INTO game_launch_profiles VALUES('demo','{}')", [])?;
        // 先让两方持有同一份检查快照。
        let initial = json!({"launch":{"args":"--original"},"runtime":{}});
        let request = json!({"expected":initial,"launch":{"migotoEnabled":true}});
        // 两个窗口使用独立连接。另一个入口在预检后保存启动参数或运行环境，旧结果不再适用。
        for changed in [json!({"args":"--new"}), json!({"args":"--original","forceRenderer":true})] {
            let concurrent = save(second, "demo", json!({"launch":changed}))?;
            assert_eq!(patch(first, "demo", request.clone())?, json!({"conflict":true,"profile":concurrent}));
            assert_eq!(stored(second, "demo")?, Some(concurrent));
        }
        let mut next = initial.clone();
        next["runtime"] = json!({"steamAppId":"changed"});
        save(second, "demo", next)?;
        assert_eq!(patch(first, "demo", request.clone())?["conflict"], true);
        // 仅名称或未知扩展变化不应阻止启用，回执必须与另一连接读取的结果相同。
        let mut latest = initial;
        latest["info"] = json!({"displayName":"new","custom":1});
        latest["launch"]["extension"] = json!({"extra":"preserved"});
        save(second, "demo", latest.clone())?;
        latest["launch"]["migotoEnabled"] = Value::Bool(true);
        assert_eq!(patch(first, "demo", request)?, json!({"conflict":false,"profile":latest}));
        assert_eq!(stored(second, "demo")?, Some(latest));
        Ok(())
    }

    #[test]
    fn partial_edits_require_a_baseline_and_explicitly_allowed_fields() -> io::Result<()> {
        let base = json!({"launch":{},"runtime":{}});
        for invalid in [json!({}), json!({"args":"--new"}), json!({"forceRenderer":null}), json!({"migotoMode":"missing"})] {
            assert!(Patch::try_from(json!({"launch":invalid,"expected":base})).is_err());
        }
        assert!(Patch::try_from(json!({"launch":{"forceRenderer":true}})).is_err());
        // 原生模式禁止启用，仍能关闭先前的开关。关闭不能顺带切换模式。
        let native = json!({"runtime":{"mode":"native"},"launch":{"migotoEnabled":true}});
        let disable = Patch::try_from(json!({"launch":{"migotoEnabled":false},"expected":native}))?;
        assert!(disable.matches(&native)?);
        assert!(!disable.matches(&base)?);
        let enable = Patch::try_from(json!({"launch":{"migotoEnabled":true},"expected":native}))?;
        assert!(!enable.matches(&native)?);
        assert!(Patch::try_from(json!({"launch":{"migotoEnabled":false,"migotoMode":"dx12"},"expected":native})).is_err());
        // 与预检后并发修改强制渲染器一样，提交本身也不能绕过预检切换它。
        assert!(Patch::try_from(json!({"launch":{"migotoEnabled":true,"forceRenderer":true},"expected":base})).is_err());
        Ok(())
    }
}
