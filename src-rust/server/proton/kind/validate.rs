//! 校验单个组件可展示、可操作及可安装的元数据。

use super::{Action, Archive, Component, LegacyChoice, valid_id};
use std::{collections::HashSet, io};

// 组件迁移不允许触碰既有的用户数据根或保留目录。
fn library_directory(value: &str) -> bool {
    visible_segment(value)
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "cache" | "config" | "games" | "logs" | "mods" | "prefix" | "resource" | "recovery"
        )
}

fn visible_segment(value: &str) -> bool {
    segment(value) && !value.starts_with('.')
}

pub(super) fn segment(value: &str) -> bool {
    (1..=96).contains(&value.len())
        && !matches!(value, "." | "..")
        && value.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

impl Component {
    // 字段错误保留组件和用途，便于定位发布包中的具体登记。
    pub(super) fn validate(&self) -> io::Result<()> {
        let categories = [
            ("公开信息", self.valid_metadata()),
            ("版本库权限", self.valid_actions()),
            ("安装目录、清单或收据", self.valid_paths()),
            ("归档布局", self.archive.valid()),
            ("旧版偏好", self.legacy_choices.iter().all(|(name, choice)| segment(name) && choice.valid())),
        ];
        let issue = categories.into_iter().find(|(_, valid)| !valid);
        match issue {
            Some((field, _)) => Err(io::Error::new(io::ErrorKind::InvalidData, format!("兼容组件 {} 的{field}无效", self.public_id))),
            None => Ok(()),
        }
    }

    // 显示标签允许多语言文本，公开路由和持久身份使用各自的标识语法。
    fn valid_metadata(&self) -> bool {
        super::super::version_library::valid_component_id(&self.public_id)
            && valid_id(&self.storage)
            && valid_label(&self.label)
            && valid_navigation(&self.navigation)
    }

    fn valid_actions(&self) -> bool {
        let actions: HashSet<_> = self.actions.iter().copied().collect();
        self.actions.len() == actions.len() && self.can_discover() && self.valid_operations(&actions)
    }

    // 外部发现使用已有的导入登记，只能由有实际运行入口的组件使用。
    fn can_discover(&self) -> bool {
        !self.external_discovery || matches!(self.archive, Archive::Executable { .. })
    }

    // 远程浏览可独立启用。入队需有版本清单，修改和向导需有可读的本地视图。
    fn valid_operations(&self, actions: &HashSet<Action>) -> bool {
        if !actions.contains(&Action::Local) {
            return !self.setup && self.actions == [Action::Remote];
        }
        actions.iter().all(|action| self.supports(*action, actions))
    }

    fn supports(&self, action: Action, actions: &HashSet<Action>) -> bool {
        match action {
            Action::Install => actions.contains(&Action::Remote),
            Action::Import | Action::Forget => self.external_discovery,
            _ => true,
        }
    }

    // 源文件必须在独立兼容组件目录，收据名须使用宿主命名空间。
    fn valid_paths(&self) -> bool {
        let source = self.source.strip_suffix("/sources.toml");
        library_directory(&self.directory)
            && library_directory(&self.storage)
            && source.is_some_and(visible_segment)
            && valid_marker(&self.marker)
    }
}

// 翻译键允许字母、数字和连字符，点分片段不能留空。
fn valid_navigation(value: &str) -> bool {
    value.len() <= 128 && value.split('.').all(|key| !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn valid_label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn valid_marker(marker: &str) -> bool {
    segment(marker) && marker.starts_with(".ssmt4-") && marker.ends_with(".toml")
}

// 历史选择项只能按受管标识或外部来源匹配；目录选项不得附带版本条件。
impl LegacyChoice {
    fn valid(&self) -> bool {
        let rule = self.family.is_some() || self.source.is_some() || self.suffix.is_some();
        !self.label.trim().is_empty() && (self.directory == Some(true)) != rule
    }
}
