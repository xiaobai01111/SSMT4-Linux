//! 桌面编辑器只提交草稿和原始基线，游戏登记和资源模板决定缺省值。
//! 导入先生成可编辑投影，不启动游戏，也不保存或改写旧配置。
use super::{Options, input, runtime};
use crate::server::resource_updater::game;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    sync::LazyLock,
};

pub(super) fn template() -> io::Result<&'static Value> {
    static TEMPLATE: LazyLock<io::Result<Value>> = LazyLock::new(|| {
        let mut model = super::super::options::template()?.clone();
        model["runtime"] = runtime::defaults()?.clone();
        Ok(model)
    });
    TEMPLATE.as_ref().map_err(|e| io::Error::other(e.to_string()))
}

// 查询和导入均不保存。文件解析只返回完整草稿，提交时仍需携带当前基线。
pub(in crate::server::game_launch) fn query((db, id): (&Connection, &str), action: &str, reader: impl Read) -> io::Result<Value> {
    match action {
        "import-draft" => import(db, id, reader),
        "preview" | "paths" => runtime::inspect((db, id), input(reader)?, action),
        _ => Err(super::super::invalid_request()),
    }
}

// 与资源列表使用同一来源。只有安装登记而没有资源时仍允许用户编辑，名称回退到游戏 ID。
pub(super) fn defaults(db: &Connection, id: &str) -> io::Result<Value> {
    let name = if let Some(names) = game::worktree_names()? {
        let registered = names.get(id);
        registered.cloned()
    } else {
        db.query_row("SELECT name FROM game_resources WHERE id=?1", [id], crate::server::database::first_column::<String>)
            .optional()
            .map_err(io::Error::other)?
    };
    let mut model = template()?.clone();
    model["info"]["configName"] = json!(id);
    model["info"]["displayName"] = json!(name.as_deref().unwrap_or(id));
    Ok(model)
}

// 递归裁掉旧表单未呈现的字段，保留每个字段在后端模型中的真实缺省值。
pub(super) fn visible_fields(model: &mut Value, draft: &Value) {
    let (Some(fields), Some(submitted)) = (model.as_object_mut(), draft.as_object()) else { return };
    fields.retain(|key, _| submitted.contains_key(key));
    for (key, value) in fields {
        visible_fields(value, &submitted[key]);
    }
}

// 复用运行时的递归投影和环境变量类型。外部文件不能用错误类型覆盖缺省项。
pub(super) fn project(model: &Value, source: &Value) -> io::Result<Value> {
    let profile = runtime::fill(model, Some(source))?;
    let info = &profile["info"];
    let background = info["backgroundType"].as_str();
    let fit = info["fit"].as_str();
    if !matches!((background, fit), (Some("image" | "video"), Some("cover" | "contain" | "fill"))) {
        return Err(io::Error::other("游戏背景设置无效。"));
    }
    Options::new(&profile)?;
    Ok(profile)
}

// 只有文件导入识别 TOML，旧 JSON 由原有记录解析器处理。解析失败时不回显环境变量内容。
fn import_source(reader: impl Read) -> io::Result<Value> {
    let bytes = super::payload(reader, super::LIMIT)?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    if bytes.trim_ascii_start().starts_with(b"{") {
        return super::parse_record(bytes).map(|(value, _)| value);
    }
    // 空文件和只有注释的文档都是合法的 TOML，但不能将其当作重置全部草稿的请求。
    let value = crate::server::metadata::resources::toml_value(bytes).map_err(|_| io::Error::other("游戏配置 TOML 无效。"))?;
    match value {
        Value::Object(fields) if !fields.is_empty() => super::normalize_record(fields).map(|(value, _)| value),
        _ => Err(io::Error::other("游戏配置为空。")),
    }
}

// 导入复用配置文件大小和旧分组检查，遇到未识别扩展不隐式删掉它们。
fn import(db: &Connection, id: &str, reader: impl Read) -> io::Result<Value> {
    let source = import_source(reader)?;
    let projected = project(&defaults(db, id)?, &source)?;
    if !represented(&source, &projected) {
        return Err(io::Error::other("导入的游戏配置包含当前版本无法保留的字段。"));
    }
    Ok(projected)
}

// 缺省字段由模板补齐，已经提供的字段必须全部可表示。文件校验失败时前端保留现有草稿。
fn represented(source: &Value, model: &Value) -> bool {
    match (source, model) {
        (Value::Object(fields), Value::Object(_)) => fields.iter().all(|(k, v)| represented(v, &model[k])),
        (Value::Array(rows), Value::Array(list)) => rows.iter().zip(list).all(|(a, b)| represented(a, b)),
        _ => !model.is_null() && source == model,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_formats_preserve_inputs_and_leave_ipc_as_json() -> io::Result<()> {
        let body = "\u{feff}# Example\n[info]\nversion = '2'\n[launch]\nargs = '--draft'\n[[launch.env]]\nkey = 'A'\nvalue = 'a=b'";
        let legacy = r#" {"info":{"version":"2"},"launch":{"args":"--draft","env":[{"key":"A","value":"a=b"}]}}"#;
        let source = import_source(body.as_bytes())?;
        assert_eq!(source, import_source(legacy.as_bytes())?);
        assert_eq!(source["info"], json!({}));
        assert!(represented(&source, &project(template()?, &source)?));
        // 启动预览等其他入口继续要求原有的 JSON 消息。
        assert!(input(body.as_bytes()).is_err());
        Ok(())
    }

    #[test]
    fn file_import_rejects_empty_duplicate_or_oversized_input() {
        for body in ["", "# empty", "unknown = true", "[launch]\nargs='SECRET'\nargs='other'", "[runtime]\nrate=nan"] {
            let failure = import_source(body.as_bytes()).expect_err("不能解析为可编辑草稿");
            assert!(!failure.to_string().contains("SECRET"));
        }
        // 保持原有读入上限，即使主体之前的大量注释不会进入配置快照。
        let oversized = std::io::repeat(b'#').take(super::super::LIMIT as u64 + 1);
        assert!(import_source(oversized).unwrap_err().to_string().contains("8 MiB"));
    }

    #[test]
    fn import_checks_types_and_retains_the_entire_input_before_replacing_a_draft() -> io::Result<()> {
        // 缺字段是可兼容的旧配置；错误模式和未来字段则不能悄悄降级或被整体替换。
        let input = json!({"launch":{"args":"-demo","env":[{"key":"LANG"}]}});
        let projected = project(template()?, &input)?;
        assert!(represented(&input, &projected));
        assert_eq!(projected["launch"]["migotoMode"], "dx11");
        assert_eq!(projected["launch"]["env"][0]["value"], "");
        assert!(!represented(&json!({"launch":{"extensionExample":42}}), &projected));
        assert!(!represented(&json!({"info":{"future":null}}), &projected));
        for bad in [json!({"launch":{"migotoMode":"unknown"}}), json!({"info":{"fit":"custom"}}), json!({"runtime":{"proton":null}})] {
            assert!(project(template()?, &bad).is_err());
        }
        Ok(())
    }
}
