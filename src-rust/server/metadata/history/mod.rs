//! 旧历史仅供分页浏览；活动下载和维护由业务库独立结算。
mod page;
use super::invalid;
pub(super) use page::display;

const DOWNLOAD: &str = "download-history";
const CLEAR: &str = "download-history-state";
const MAINTENANCE: &str = "maintenance-history";
const CLEAR_KEY: &str = "visibility";
// 归档格式把 SQLite 有符号 64 位任务号、次序和世代号写成十进制字符串。
// Web 页面直接显示字符串，绝不经 JavaScript 的安全整数范围转换。

pub(super) fn is_kind(kind: &str) -> bool {
    matches!(kind, DOWNLOAD | CLEAR | MAINTENANCE)
}

fn terminal(phase: &str) -> bool {
    matches!(phase, "complete" | "cancelled" | "failed")
}

// 安装历史保留已退役组件的稳定标识。
fn subject_kind(kind: &str) -> bool {
    matches!(kind, "game" | "migoto" | "remote_mod" | "launcher_installer") || crate::server::proton::valid_component_id(kind)
}

fn identity(value: &str) -> Option<&str> {
    // 标识可以包含冒号（远程 Mod），但不能是 URL、命令行或其他寻址指令。
    (!value.is_empty() && value.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':' | b'+')))
        .then_some(value)
}
