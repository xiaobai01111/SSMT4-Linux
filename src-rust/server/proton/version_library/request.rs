//! 使用同一组参数约束为业务助手和宿主白名单解码命令。

use super::{Action, catalog};
use std::path::Path;

// 命令中的形状用于宿主边界检查；是否允许执行在当前资源索引中重新确认。
pub(super) enum Command<'a> {
    Local,
    Remote { refresh: bool },
    CanImport,
    Change(Change<'a>),
}

// 把持久化修改与读取分开，所有成功的忘记或卸载都返回 null。
pub(super) enum Change<'a> {
    Import(&'a Path),
    Forget(&'a Path),
    Remove(&'a str),
}

impl<'a> Command<'a> {
    pub(super) fn from_args(args: &[&'a str]) -> Option<(&'a str, Self)> {
        let (id, action) = args.split_first().filter(|(id, _)| valid_component_id(id))?;
        let command = match action {
            ["local"] => Self::Local,
            ["remote"] | ["remote", "--refresh"] => Self::Remote { refresh: action.len() == 2 },
            ["can-import"] => Self::CanImport,
            [action, target] => Self::Change(Change::with_target(action, target)?),
            _ => return None,
        };
        Some((id, command))
    }

    pub(super) fn action(&self) -> Action {
        // 打开选择器与实际导入共用声明权限，校验阶段不会改变登记。
        match self {
            Self::Local => Action::Local,
            Self::Remote { .. } => Action::Remote,
            Self::CanImport => Action::Import,
            Self::Change(change) => change.action(),
        }
    }
}

impl<'a> Change<'a> {
    fn with_target(action: &str, target: &'a str) -> Option<Self> {
        // 受管卸载以附件标识定位，只有外部登记操作接收本机绝对目录。
        let path = Path::new(target);
        match action {
            "remove" if catalog::valid_id(target) => Some(Self::Remove(target)),
            "import" if path.is_absolute() => Some(Self::Import(path)),
            "forget" if path.is_absolute() => Some(Self::Forget(path)),
            _ => None,
        }
    }

    fn action(&self) -> Action {
        // 同一外部目录可以忘记登记，但卸载必须持有受管附件 ID。
        match self {
            Self::Import(_) => Action::Import,
            Self::Forget(_) => Action::Forget,
            Self::Remove(_) => Action::Remove,
        }
    }
}

pub fn valid_version_library_request(args: &[&str]) -> bool {
    // 参数试读只用于白名单，实际执行阶段会按资源声明重新检查动作。
    args == ["catalog"] || Command::from_args(args).is_some()
}

// Rust 和窗口共用 ASCII 标识协议，拒绝可能进入原型链的保留项。
pub(in crate::server::proton) fn valid_component_id(id: &str) -> bool {
    let first = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=96).contains(&id.len())
        && id.bytes().next().is_some_and(first)
        && id.bytes().all(|b| first(b) || matches!(b, b'_' | b'-'))
        && !matches!(id, "constructor" | "prototype")
}
