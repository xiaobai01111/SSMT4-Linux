//! 恢复命令只接受计划和凭据，不允许客户端选择宿主写入路径。

use super::{MIB, Operation, game_id, hex};
use ssmt4_linux::metadata::{DIAGNOSTIC_EXPORT_INPUT_LIMIT, PORTABLE_SETTINGS_INPUT_LIMIT};
use uuid::Uuid;

pub(super) fn allowed(args: &[&str]) -> Option<Operation> {
    // 便携设置和报告都不通过位置参数选择文件；窗口桥只给指定正文限额。
    let bytes = match args {
        ["status" | "check" | "safe-repair" | "cancel" | "history" | "diagnostic-preview" | "restart"]
        | ["check-browser-offline"]
        | ["check", "--browser-unavailable"] => 0,
        ["check-interactive"] | ["check-interactive", "--browser-unavailable"] => {
            return Some(Operation { check: true, ..Operation::input(0) });
        }
        ["diagnostic-save"] => DIAGNOSTIC_EXPORT_INPUT_LIMIT,
        ["portable-select" | "portable-save" | "portable-verify" | "portable-queue"] => PORTABLE_SETTINGS_INPUT_LIMIT,
        _ => return recovery(args),
    };
    Some(Operation::input(bytes))
}

fn recovery(args: &[&str]) -> Option<Operation> {
    // 这里只确认计划和报告身份；实际发布由原生启动维护。
    match args {
        ["history", cursor] if cursor.parse::<i64>().is_ok_and(|n| n > 0) => Some(Operation::input(0)),
        ["repair-game-evidence", key, report] if hex(report, 64) && evidence_key(key) => Some(Operation::input(0)),
        ["plan" | "rebuild" | "rebuild-browser-profile"] | ["plan" | "rebuild", "--browser-unavailable"] => Some(Operation::input(MIB)),
        _ => browser(args),
    }
}

fn evidence_key(key: &str) -> bool {
    // 一项证据只认同一游戏和正整数安装代次，不能指代任意相对路径。
    key.split_once('/').is_some_and(|(game, job)| {
        let positive = job.as_bytes().first().is_some_and(|first| (b'1'..=b'9').contains(first));
        game_id(game) && positive && job.parse::<i64>().is_ok()
    })
}

fn browser(args: &[&str]) -> Option<Operation> {
    // 这里只核对参数形状；浏览器帧还要匹配当前窗口的会话凭据和来源。
    match args {
        [action @ ("browser-source-target" | "browser-source-result"), session, digest, report] => {
            browser_archive(action, (session, digest, report))
        }
        ["browser-data" | "browser-prepare" | "browser-finish", session, origin]
        | ["browser-window", session, origin, "start" | "check" | "sample" | "close"]
            if Uuid::parse_str(session).is_ok() && browser_origin(origin) =>
        {
            Some(Operation::input(16 * MIB))
        }
        _ => None,
    }
}

fn browser_archive(action: &str, (session, digest, report): (&str, &str, &str)) -> Option<Operation> {
    if Uuid::parse_str(session).is_err() || !hex(digest, 64) || !hex(report, 64) {
        return None;
    }
    // 只取目标时没有正文；只有回传实际档案核对结果才接受较大正文。
    let bytes = if action == "browser-source-target" { 0 } else { 16 * MIB };
    Some(Operation::input(bytes))
}

fn browser_origin(value: &str) -> bool {
    value == "file://" || value.strip_prefix("http://127.0.0.1:").is_some_and(|port| port.parse::<u16>().is_ok_and(|port| port != 0))
}
