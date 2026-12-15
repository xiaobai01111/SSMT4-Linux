//! 两种桌面启动方式下从界面回执反查同一会话中的真实原生故障。
use super::*;
use std::env;

fn reproduce(hosted: bool) -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = root.join("src-rust/tests/logging/fixtures");
    // 夹具替代窗口程序，宿主和会话记录器仍由实际产品入口启动。
    let reply = temp.path().join("replies.json");
    let search = env::var_os("PATH").unwrap_or_default();
    let search = env::join_paths(std::iter::once(fixture.clone()).chain(env::split_paths(&search)))?;
    // 独立协议夹具不加载 Electron 主入口；先完成生产桌面在建窗前已完成的布局引导。
    if !hosted {
        let setup = Command::new(APP).env("HOME", temp.path()).arg("storage-bootstrap").output()?;
        assert!(setup.status.success(), "{setup:?}");
    }
    let mut cmd = if hosted { Command::new(APP) } else { Command::new("node") };
    if hosted {
        cmd.arg("desktop");
    } else {
        cmd.arg(fixture.join("business.mjs"));
    }
    let output = cmd
        .current_dir(root)
        .env("HOME", temp.path())
        .env_remove("XDG_DATA_HOME")
        .env("PATH", search)
        .env_remove("SSMT4_LOG_SOCKET")
        .env_remove("SSMT4_DOWNLOAD_SOCKET")
        .env("SSMT4_HOST_BINARY", APP)
        .env("SSMT4_TEST_BUSINESS", &reply)
        .output()?;
    // 等子进程退出再读日志，以同时覆盖窗口关闭后的会话排空。
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let replies: Value = serde_json::from_slice(&fs::read(reply)?)?;
    let saved = saved_session(temp.path(), &output)?;
    verify(&replies, &saved);
    Ok(())
}

// 用界面收到的诊断号关联原生记录，不依赖异步消息在日志中的到达顺序。
fn verify(replies: &Value, logs: &str) {
    for (index, expected) in [(0, "找不到此游戏的登记"), (1, "没有这个下载任务"), (2, "没有这个下载任务"), (4, "旧部署记录已变化")]
    {
        let id = replies[index]["operationId"].as_str().unwrap();
        // 桥保留原生业务原因，只有界面和落盘日志才格式化诊断号。
        let reason = replies[index]["error"].as_str().unwrap();
        assert!(reason.contains(expected) && !reason.contains(id), "{replies}");
        // 如果同一失败在原生与页面各写一次，这里的唯一性断言会立即失败。
        let events: Vec<_> = logs.lines().filter(|line| line.contains(id)).collect();
        assert_eq!(events.len(), 1, "{logs}");
        assert!(events[0].contains(expected));
        assert!(events[0].contains(" ERROR ["));
        if index < 2 {
            assert!(events[0].contains(" ERROR [core"));
        }
    }
    // 两次同资源的轮询失败必须沿用第一次诊断号，方便连到同一条原生原因。
    assert_eq!(replies[2], replies[3]);
}

#[test]
fn desktop_business_failures_are_searchable() -> TestResult {
    reproduce(true)
}

#[test]
fn standalone_business_failures_are_searchable() -> TestResult {
    reproduce(false)
}
