//! v3 文档以整数标记版本，其余字段一律是字符串。保留 .conf 文件名和原有的归属校验。

use super::{INSTALL_DIR, LANGUAGE, Scope, Settings, VERSION, invalid};
use std::{io, path::Path};

/// 空行可用于分段；键名使用 ASCII 字母、数字和下划线，值必须能原样写回一行。
fn check_entry(key: &str, value: &str) -> io::Result<()> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(invalid(format!("无效的配置键 {key:?}")));
    }
    if value.chars().any(char::is_control) {
        return Err(invalid(format!("字段 {key} 含有控制字符")));
    }
    Ok(())
}

/// 语言由 2 到 8 个 ASCII 字母及可选的连字符子标签组成，例如 zh-Hans-CN。
fn language_tag(value: &str) -> bool {
    let mut parts = value.split('-');
    let primary = parts.next().unwrap_or_default();
    (2..=8).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|part| (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// 安装目录允许尚未创建，只验证绝对路径。未知键也要满足单行格式，以便无损保存。
pub(super) fn check_fields(scope: Scope<'_>, fields: &Settings) -> io::Result<()> {
    for (key, value) in fields {
        check_entry(key, value)?;
        match (scope, key.as_str()) {
            (_, "version" | "game_id") => return Err(invalid(format!("{key} 是保留文件头"))),
            (Scope::Global, LANGUAGE) if !language_tag(value) => {
                return Err(invalid(format!("language 不是有效的语言标记: {value:?}")));
            }
            (Scope::Game(_), INSTALL_DIR) if !value.is_empty() && !Path::new(value).is_absolute() => {
                return Err(invalid(format!("install_dir 必须为空或使用绝对路径: {value:?}")));
            }
            _ => {}
        }
    }
    Ok(())
}

/// 先保留文件头和全部字段，重复键即报错，以免后出现的值掩盖前一个值。
fn read_lines(text: &str) -> io::Result<Settings> {
    let mut fields = Settings::new();
    for (index, line) in text.lines().enumerate().filter(|(_, line)| !line.is_empty()) {
        let (key, value) = line.split_once('=').ok_or_else(|| invalid(format!("第 {} 行缺少等号", index + 1)))?;
        if fields.insert(key.into(), value.into()).is_some() {
            return Err(invalid(format!("重复的配置键 {key}")));
        }
    }
    Ok(fields)
}

// 旧文件在首个等号处分隔，值保留字面引号、井号及空格。不能先用 TOML 猜测旧值类型。
fn decode(text: &str) -> io::Result<Settings> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.lines().any(|line| matches!(line, "version=1" | "version=2")) {
        // 两种头部混用时拒绝整个文件，不能把新版本头当成未知偏好字段。
        if text.lines().any(|line| line.starts_with("version ")) {
            return Err(invalid("配置版本声明冲突"));
        }
        return read_lines(text);
    }
    decode_toml(text)
}

fn decode_toml(text: &str) -> io::Result<Settings> {
    // 解析器错误可能包含私人路径或凭据，诊断只报告格式和版本。
    let mut table: toml::Table = toml::from_str(text).map_err(|_| invalid("配置版本或 TOML 格式无效"))?;
    let Some(toml::Value::Integer(version)) = table.remove("version") else {
        return Err(invalid("缺少有效的配置版本"));
    };
    if version.to_string() != VERSION {
        return Err(invalid("不支持的 TOML 配置版本"));
    }
    let mut fields = Settings::from([("version".to_owned(), VERSION.to_owned())]);
    for (key, value) in table {
        let toml::Value::String(value) = value else { return Err(invalid("配置字段必须为字符串")) };
        fields.insert(key, value);
    }
    Ok(fields)
}

/// 去除并验证归属头，保留版本号和原始字段供父模块执行迁移。
pub(in crate::server) fn read_document(scope: Scope<'_>, text: &str) -> io::Result<Settings> {
    let mut fields = decode(text)?;
    // 全局文件没有 game_id。手工复制或错放的游戏文件也须通过归属检查。
    let game_id = fields.remove("game_id");
    let declared = game_id.as_deref().map_or(Scope::Global, Scope::Game);
    if declared != scope {
        return Err(invalid(format!("配置归属不符，文件声明 {declared:?}，预期 {scope:?}")));
    }
    Ok(fields)
}

// 解析损坏正文的恢复流程复用实际写入的头，不从文件名猜测归属。
pub(in crate::server) fn header(scope: Scope<'_>) -> String {
    let mut text = format!("version = {VERSION}\n");
    if let Scope::Game(id) = scope {
        text.push_str(&format!("game_id = {}\n", toml::Value::String(id.to_owned())));
    }
    text
}

/// 先生成完整文档再开始原子替换。归属头固定在前，其余键保持字典序。
pub(in crate::server) fn render_document(scope: Scope<'_>, fields: &Settings) -> io::Result<String> {
    let mut text = header(scope);
    // 由序列化器处理引号、路径分隔符和注释符，避免值被误解释为新字段。
    text.push_str(&toml::to_string(fields).map_err(|_| invalid("无法编码 TOML 配置"))?);
    Ok(text)
}
