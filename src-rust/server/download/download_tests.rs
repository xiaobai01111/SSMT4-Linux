//! 通过下载服务的正常写入与发布路径检查 HTTP、TLS 和目标卷错误。

use super::http_fixture::Fixture;
use super::*;
use std::fs;

#[test]
fn streams_http_and_verified_https_without_replacing_targets() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/unknown":[{"framing":"chunked"}]}"#)?;
    let public = DownloadManager::for_test(Limits::default())?;
    // 只有当前用例的测试客户端显式信任这个临时 CA。
    let pem = fs::read(fx.path("ca.pem"))?;
    let private = DownloadManager::with_client(transport::Client::with_ca(&pem)?, Limits::default())?;
    let expected: Vec<u8> = (0..65537).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    for (index, route) in [(0, "/unknown"), (1, "/file")] {
        let path = fx.path(&format!("complete-{index}"));
        let mut spec = DownloadSpec::new(fx.url(index, route), &path);
        spec.connections = Some(1);
        assert_eq!(private.download(spec.clone())?, (65537, Integrity::Unverified));
        let published = fs::read(&path)?;
        assert_eq!(published, expected);
        // 已有文件在同一请求重放时继续保留。
        assert!(private.download(spec).is_err());
    }
    // 证书颁发者未知以及同一 CA 签发给错误 IP，分别覆盖两条验证路径。
    for (client, index) in [(&public, 1), (&private, 2)] {
        let path = fx.path("must-be-absent");
        assert!(client.download(DownloadSpec::new(fx.url(index, "/file"), &path)).is_err());
        assert!(!path.exists());
    }
    Ok(())
}

#[test]
fn truncated_and_non_success_bodies_never_publish() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/short":[{"short":19,"repeat":true}],"/missing":[{"status":404,"repeat":true}]}"#)?;
    let manager = DownloadManager::for_test(Limits::default())?;
    // 两种失败都必须发生在最终文件可见之前。
    for route in ["/short", "/missing"] {
        let path = fx.path("absent");
        let mut spec = DownloadSpec::new(fx.url(0, route), &path);
        spec.connections = Some(1);
        let DownloadError::TaskFailed(cause) = manager.download(spec).unwrap_err() else {
            panic!("同步接口必须返回下载的实际回执")
        };
        if route == "/short" {
            assert!(matches!(*cause, DownloadError::NetworkPaused(_)));
            // 网络暂停保留独占目标；下一种失败必须真的访问来源，而非命中同名占用。
            let tasks = manager.list();
            assert_eq!(tasks[0].phase, Phase::Paused);
            manager.cancel(tasks[0].id)?;
        } else {
            assert!(matches!(*cause, DownloadError::Transport(_)));
        }
        assert!(!path.exists());
    }
    Ok(())
}
