//! 环境由读取回调提供，测试并行运行时不改动进程代理。

use super::{Routes, Url};

fn environment(entries: &[(&str, &str)]) -> Routes {
    Routes::environment(|key| entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string()))
}

// 使用不同端口标识代理，无须在测试环境提供真实的外部代理服务。
fn port(routes: &Routes, address: &str) -> Option<u16> {
    let url = Url::parse(address).unwrap();
    routes.for_url(&url).unwrap().map(|proxy| proxy.port())
}

#[test]
fn scheme_and_fallback_are_selected_for_each_destination() {
    let http = "http://example.org/a";
    let https = "https://example.org/b";
    // 跳转时跟随当前目标协议，不能被通用代理或上次请求锁定。
    let routes =
        environment(&[("http_proxy", "http://proxy:8080"), ("HTTPS_PROXY", "https://proxy:8443"), ("ALL_PROXY", "http://proxy:8888")]);
    assert_eq!(port(&routes, http), Some(8080));
    assert_eq!(port(&routes, https), Some(8443));
    // 只有通用变量可以跨协议回退，HTTP_PROXY 不代替 HTTPS_PROXY。
    let fallback = environment(&[("https_proxy", " "), ("all_proxy", "http://proxy:9000")]);
    assert_eq!(port(&fallback, https), Some(9000));
    assert_eq!(port(&environment(&[("HTTP_PROXY", "http://proxy:8080")]), https), None);
    assert_eq!(port(&Routes::new("direct"), http), None);
    assert_eq!(port(&Routes::new("http://[::1]:8000"), https), Some(8000));
}

#[test]
fn bypass_obeys_domain_boundaries_ports_and_literal_networks() {
    let routes = environment(&[
        ("ALL_PROXY", "http://proxy:9999"),
        ("no_proxy", " .Example.org, *.test.net:443, 10.0.0.0/8, [2001:db8::1]:443, fd00::/8 "),
    ]);
    // 子域、显式端口和默认端口应得到一致处理。
    for address in [
        "https://example.org",
        "https://a.example.org.",
        "https://b.test.net",
        "http://10.2.3.4",
        "https://[2001:db8::1]",
        "https://[fd12::1]",
    ] {
        assert_eq!(port(&routes, address), None, "{address}");
    }
    // 容易误匹配的域名后缀、端口和相邻网段仍须走代理。
    for address in ["https://notexample.org", "https://b.test.net:444", "http://11.0.0.1", "http://[2001:db8::1]"] {
        assert_eq!(port(&routes, address), Some(9999), "{address}");
    }
    let bypass = environment(&[("NO_PROXY", "*"), ("HTTP_PROXY", "http://proxy:8080")]);
    assert_eq!(port(&bypass, "http://example.org"), None);
}

#[test]
fn invalid_proxy_is_recoverable_without_disclosing_the_endpoint() {
    let routes = environment(&[("HTTPS_PROXY", "socks5://private.invalid:1080")]);
    let error = routes.for_url(&Url::parse("https://example.org").unwrap()).unwrap_err();
    assert!(error.recoverable());
    assert!(!error.to_string().contains("private"));
    assert_eq!(port(&routes, "http://example.org"), None);
    // 无论手动还是环境代理，回环请求都不经代理转发。
    for address in ["https://localhost.", "https://127.10.0.1", "https://[::1]", "https://[::ffff:127.0.0.1]"] {
        assert_eq!(port(&routes, address), None);
        assert_eq!(port(&Routes::new("http://proxy:8080"), address), None);
    }
}
