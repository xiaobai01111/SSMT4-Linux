//! 工具配置中的路径始终来自用户档案。声明仅指定读写语义与独立副本的单层文件名。
use super::{Field, Kind, Protocol, Value, invalid, io, tool};
use crate::server::game_install::manifest::validate_path;
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Permission {
    Read,
    Write,
}

pub(crate) struct Directory<'a> {
    pub path: &'a Path,
    pub writable: bool,
    pub subject: &'static str,
}

pub(crate) struct Paths<'a> {
    pub directories: Vec<Directory<'a>>,
    pub source: &'a Path,
    pub copy: &'static str,
}

// 逗号拆分搜索路径，百分号可以触发宏展开，控制字符可能分割 INI 行。
pub(crate) fn valid_path(path: &str) -> bool {
    Path::new(path).is_absolute() && path.trim_end() == path && !path.chars().any(invalid_character)
}

fn invalid_character(c: char) -> bool {
    c.is_control() || r#"\:<>"|?*,%"#.contains(c)
}

impl Field {
    pub(super) fn accepts_path(&self, path: &str) -> bool {
        // 空值沿用受管目录。保存时允许离线卷，本次会话另外检查读写权限。
        path.is_empty() || valid_path(path) && self.suffix.as_ref().is_none_or(|suffix| path.to_ascii_lowercase().ends_with(suffix))
    }

    pub(super) fn valid_path_declaration(&self) -> bool {
        // 默认值不允许指定宿主路径。文件只能通过已验证的 INI 副本交付。
        self.default.as_ref().and_then(Value::as_str) == Some("")
            && match self.kind {
                Kind::Directory => self.access.is_some() && self.suffix.is_none(),
                Kind::File => self.access.is_none() && self.suffix.as_deref() == Some(".ini"),
                _ => false,
            }
    }
}

pub(super) fn valid_copy(name: &str) -> bool {
    // 复用 Windows 保留设备名检查，不接受可进入父目录或解释成盘符的路径。
    let Some(stem) = name.strip_suffix(".ini") else { return false };
    super::render::token(stem) && !stem.contains('.') && validate_path(name).is_ok()
}

// 只能选择这个受管协议允许检查的目录，不读取快照里其他模式的路径。
pub(crate) fn paths(settings: &Value) -> io::Result<Paths<'_>> {
    let declaration = tool(Protocol::Addon)?;
    let mut directories = Vec::new();
    for field in &declaration.fields {
        let Some(access) = &field.access else { continue };
        let Some(path) = settings[&field.key].as_str().filter(|s| !s.is_empty()) else { continue };
        directories.push(Directory {
            path: Path::new(path),
            writable: matches!(access, Permission::Write),
            subject: field.subject.as_deref().unwrap_or_default(),
        });
    }
    // 没有定制预设时，保留独占副本名称供预览，暂存器不会创建空文件。
    let (key, copy) = declaration.preview.iter().find_map(|row| row.copy_pair()).ok_or_else(|| invalid("缺少工具预设副本声明。"))?;
    let source = Path::new(settings[key].as_str().unwrap_or_default());
    Ok(Paths { directories, source, copy })
}
