//! 验证 Runtime 诊断与数据库就绪状态可以独立交付。

use super::*;

#[test]
fn rejected_runtime_keeps_existing_window_and_recovery_channel() -> io::Result<()> {
    let private = tempfile::tempdir()?;
    let mut hello = Handshake::without_layout(&private, io::Error::other("既有布局提示"))?;
    assert!(!hello.runtime_unavailable);
    hello.database_ready = true;
    hello.runtime_snapshot = true;
    // Runtime 校验可能晚于数据库就绪，恢复窗口仍需通过该数据库状态进入原生维护入口。
    hello.runtime_unavailable(&io::Error::other("运行声明快照损坏"));
    let wire = serde_json::to_value(&hello)?;
    assert_eq!(wire["runtimeSnapshot"], false);
    assert_eq!(wire["runtimeUnavailable"], true);
    assert_eq!(wire["databaseReady"], true);
    assert_eq!(wire["needsAttention"], true);
    assert_eq!(wire["reason"], "既有布局提示；运行声明快照损坏");
    Ok(())
}
