//! UTF-8 文件每行一个键值对。只在第一个等号处分隔，避免截断用户的路径或其他值。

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

/// 去除并验证归属头，保留版本号和原始字段供父模块执行迁移。
pub(in crate::server) fn read_document(scope: Scope<'_>, text: &str) -> io::Result<Settings> {
    let mut fields = read_lines(text)?;
    // 全局文件没有 game_id。手工复制或错放的游戏文件也须通过归属检查。
    let game_id = fields.remove("game_id");
    let declared = game_id.as_deref().map_or(Scope::Global, Scope::Game);
    if declared != scope {
        return Err(invalid(format!("配置归属不符，文件声明 {declared:?}，预期 {scope:?}")));
    }
    Ok(fields)
}

/// 调用方先验证，再将有序字段编码为稳定的文本；文件头始终由 Config 写入。
pub(in crate::server) fn render_document(scope: Scope<'_>, fields: &Settings) -> String {
    let mut text = format!("version={VERSION}\n");
    if let Scope::Game(id) = scope {
        text.push_str(&format!("game_id={id}\n"));
    }
    for (key, value) in fields {
        text.push_str(&format!("{key}={value}\n"));
    }
    text
}
