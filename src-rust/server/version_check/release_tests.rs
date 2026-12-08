//! 按真实响应的状态、正文和分页头提供夹具，不访问网络或用户配置。

use super::*;
use ureq::http::header;

const LATEST: &str = "https://api.github.com/repos/Owner/Project/releases/latest";
const LIST: &str = "https://api.github.com/repos/Owner/Project/releases";
const PAGE: &str = "https://github.com/Owner/Project/releases";
const ALPHA: &str = r#"[{"tag_name":"v1.0.0-alpha","draft":false,"prerelease":true}]"#;
// 故意把下一页放在其他主机，验证查询只使用来源仓库，不跟随响应中的地址。
const NEXT: &str = r#"<https://other.example/elsewhere?page=2>; rel="next""#;
const PREVIOUS: &str = r#"</releases?page=1>; rel="prev", </releases?page=1>; rel="first""#;

fn source(release_url: &str) -> Source {
    Source {
        name: "测试来源".into(),
        release_url: release_url.into(),
        tag_pointer: "/tag_name".into(),
        tag_prefix: None,
        page_url: PAGE.into(),
    }
}

fn page(status: u16, body: &str) -> Response<Body> {
    // 夹具走正式的 JSON 解码和正文限额，不预先构造可信的发布条目。
    Response::builder().status(status).body(Body::builder().data(body.as_bytes().to_vec())).unwrap()
}

fn linked(body: &str, links: &'static str) -> Response<Body> {
    let mut response = page(200, body);
    response.headers_mut().insert(header::LINK, header::HeaderValue::from_static(links));
    response
}

fn list_report(
    source: &Source,
    (local, include_prereleases): (&Version, bool),
    replies: impl IntoIterator<Item = io::Result<Response<Body>>>,
) -> io::Result<Value> {
    let mut replies = replies.into_iter();
    let mut number = 0;
    source.resolve(
        (local, include_prereleases),
        // 正式版只对 latest 的 404 尝试列表；预发布不查询 latest。
        |url, _| {
            assert!(!include_prereleases, "预发布检测应直接查询发布列表");
            assert_eq!(url.as_str(), LATEST);
            Err(ureq::Error::StatusCode(404))
        },
        |url| {
            // 分页路径始终由活动来源生成，不能改用 Link 声明的目标。
            number += 1;
            assert_eq!(url.as_str(), format!("{LIST}?per_page=100&page={number}"));
            replies.next().expect("预期仅查询夹具提供的页")
        },
    )
}

fn fallback(source: &Source, replies: impl IntoIterator<Item = io::Result<Response<Body>>>) -> io::Result<Value> {
    list_report(source, (&Version::new(1, 0, 0), false), replies)
}

#[test]
fn latest_success_remains_authoritative_for_github_and_mirrors() -> io::Result<()> {
    // 保留 JSON Pointer、配置的查询参数、标签前缀和正式版下载页。
    for url in [LATEST, "https://mirror.example/releases/latest?track=stable"] {
        let mut source = source(url);
        source.tag_pointer = "/metadata/version".into();
        source.tag_prefix = Some("pkg-".into());
        let report = source.resolve(
            (&Version::new(1, 9, 0), false),
            |request, pointer| {
                assert_eq!(request.as_str(), url);
                assert_eq!(pointer, "/metadata/version");
                Ok("pkg-v1.10.0".into())
            },
            |_| panic!("latest 成功不应查询列表"),
        )?;
        assert_eq!(report, json!({"tag": "pkg-v1.10.0", "status": "update", "page": PAGE}));
    }
    let report = source("https://mirror.example/latest").resolve(
        (&Version::new(1, 9, 0), false),
        |_, _| Ok("nightly".into()),
        |_| panic!("镜像不应查询列表"),
    )?;
    assert_eq!(report, json!({"tag": "nightly", "status": "unknown", "page": PAGE}));
    Ok(())
}

#[test]
fn confirmed_previews_and_empty_lists_are_never_upgrades() -> io::Result<()> {
    // 同一安装版遇到更高或更低的预发布都不应收到升级入口；草稿也不可披露。
    let source = source(LATEST);
    for (body, expected) in [
        (ALPHA, json!({"status": "prerelease_only", "tag": "v1.0.0-alpha"})),
        (r#"[{"tag_name":"v2.0.0-beta","draft":false,"prerelease":true}]"#, json!({"status": "prerelease_only", "tag": "v2.0.0-beta"})),
        ("[]", json!({"status": "unavailable"})),
        (r#"[{"tag_name":"secret","draft":true,"prerelease":false}]"#, json!({"status": "unavailable"})),
    ] {
        assert_eq!(fallback(&source, [Ok(page(200, body))])?, expected);
    }
    Ok(())
}

#[test]
fn terminal_page_can_include_previous_link_without_hiding_the_preview() -> io::Result<()> {
    // 下一页仍有草稿，但公开结果只有第一页的预发布。
    let first = linked(ALPHA, NEXT);
    let last = linked(r#"[{"tag_name":"hidden","draft":true,"prerelease":false}]"#, PREVIOUS);
    let report = fallback(&source(LATEST), [Ok(first), Ok(last)])?;
    assert_eq!(report, json!({"status": "prerelease_only", "tag": "v1.0.0-alpha"}));
    Ok(())
}

#[test]
fn stable_release_beats_preview_and_drafts_across_pages() -> io::Result<()> {
    // 列表和 latest 对同一个配置指针及版本前缀必须给出相同的比较。
    // 两页都使用嵌套指针，防止分页查询悄悄切回默认 tag_name。
    let mut source = source(LATEST);
    source.tag_prefix = Some("product-".into());
    source.tag_pointer = "/metadata/version".into();
    let first = linked(r#"[{"draft":true},{"metadata":{"version":"product-v2.0.0-alpha"},"draft":false,"prerelease":true}]"#, NEXT);
    // 第一页的预发布和草稿都不能阻止使用后一页的正式版。
    let stable = page(200, r#"[{"metadata":{"version":"product-v1.0.0+build"},"draft":false,"prerelease":false}]"#);
    let report = fallback(&source, [Ok(first), Ok(stable)])?;
    assert_eq!(report, json!({"status": "current", "tag": "product-v1.0.0+build", "page": PAGE}));
    Ok(())
}

#[test]
fn failing_list_requests_do_not_hide_network_or_http_errors() {
    let source = source(LATEST);
    // 找不到仓库、无可见权限与限流都不等于仓库已经确认没有发布。
    for status in [404, 403, 429] {
        let reply = Err(io::Error::other(ureq::Error::StatusCode(status)));
        assert!(fallback(&source, [reply]).unwrap_err().to_string().contains(&status.to_string()));
    }
    // 先收到预发布也不能掩盖下一页的断线。
    let preview = linked(ALPHA, NEXT);
    let offline = Err(io::Error::new(io::ErrorKind::ConnectionReset, "连接断开"));
    assert_eq!(fallback(&source, [Ok(preview), offline]).unwrap_err().kind(), io::ErrorKind::ConnectionReset);
}

#[test]
fn unusable_list_replies_are_not_evidence_of_missing_stable_release() {
    let source = source(LATEST);
    // 部分正文、非列表、缺少发布标志或标签都不能导出用户可见状态。
    // 重定向也不能证明目标仍然是配置指向的仓库。
    let replies = [
        page(206, ALPHA),
        page(302, "[]"),
        page(200, "["),
        page(200, "{}"),
        page(200, r#"[{"tag_name":"v1.0.0-alpha","prerelease":true}]"#),
        page(200, r#"[{"tag_name":"v1.0.0-alpha","draft":false}]"#),
        page(200, r#"[{"draft":false,"prerelease":true}]"#),
    ];
    for response in replies {
        assert!(fallback(&source, [Ok(response)]).is_err());
    }
}

#[test]
fn broken_pagination_cannot_confirm_preview_only() {
    let source = source(LATEST);
    // 不可解析的 Link 可能隐藏后续页，不能把当前条目当作完整列表。
    assert!(fallback(&source, [Ok(linked(ALPHA, "rel=next"))]).is_err());
    // 上一页称还有条目时，意外的空页不足以证明列表已经完整。
    assert!(fallback(&source, [Ok(linked(ALPHA, NEXT)), Ok(page(200, "[]"))]).is_err());
}

fn unsupported_latest_cases() -> [(&'static str, u16); 8] {
    // 对镜像、代理端口或不同路径透传错误，不猜测它们的发布状态。
    [
        (LATEST, 403),
        ("https://api.github.com.evil.example/repos/Owner/Project/releases/latest", 404),
        ("https://api.github.com:8443/repos/Owner/Project/releases/latest", 404),
        ("https://api.github.com/repositories/123/releases/latest", 404),
        ("https://api.github.com/repos/Owner/nested/Project/releases/latest", 404),
        ("https://api.github.com/repos/Owner/Project%2Falt/releases/latest", 404),
        ("https://api.github.com/repos/Owner/Project/releases/latest?track=stable", 404),
        ("https://github.com/Owner/Project/releases/latest", 404),
    ]
}

#[test]
fn only_official_latest_404_allows_list_lookup() {
    // 官方地址的非 404 错误同样不能靠列表兜底。
    for (url, status) in unsupported_latest_cases() {
        let report = source(url).resolve(
            (&Version::new(1, 0, 0), false),
            |_, _| Err(ureq::Error::StatusCode(status)),
            |_| panic!("自定义接口或非 404 响应不应查询列表"),
        );
        assert!(report.unwrap_err().to_string().contains(&status.to_string()));
    }
}

#[test]
fn preview_does_not_guess_a_list_url_for_unsupported_sources() {
    // 不支持预发布的镜像即使能返回 latest，也不能据此猜测发布列表。
    for (url, status) in unsupported_latest_cases() {
        if status != 404 {
            continue;
        }
        let preview = source(url).resolve(
            (&Version::new(1, 0, 0), true),
            |_, _| panic!("自定义接口不应回退为稳定版检测"),
            |_| panic!("自定义接口不应猜测发布列表"),
        );
        assert_eq!(preview.unwrap(), json!({"status": "preview_unsupported"}));
    }
}

#[test]
fn preview_selects_highest_comparable_release_across_pages() -> io::Result<()> {
    let mut source = source(LATEST);
    source.tag_prefix = Some("pkg-".into());
    source.tag_pointer = "/metadata/version".into();
    let first = r#"[
        {"metadata":{"version":"nightly"},"draft":false,"prerelease":false},
        {"metadata":{"version":"pkg-v2.0.0-rc.2"},"draft":false,"prerelease":true},
        {"metadata":{"version":"pkg-v99.0.0"},"draft":true,"prerelease":false},
        {"metadata":{"version":"pkg-v1.8.0"},"draft":false,"prerelease":false}
    ]"#;
    let last = r#"[
        {"metadata":{"version":"pkg-v2.0.0-rc.10"},"draft":false,"prerelease":true,"html_url":"https://untrusted.example/"},
        {"metadata":{"version":"pkg-v1.9.0"},"draft":false,"prerelease":false}
    ]"#;
    let report = list_report(&source, (&Version::new(1, 0, 0), true), [Ok(linked(first, NEXT)), Ok(page(200, last))])?;
    assert_eq!(report, json!({"tag": "pkg-v2.0.0-rc.10", "status": "update", "prerelease": true, "page": PAGE}));
    Ok(())
}

#[test]
fn preview_prefers_a_higher_stable_release_without_downgrading() -> io::Result<()> {
    // 最高正式版本相同但构建标记不同，结果必须与上游列表的巧合顺序无关。
    let releases = r#"[
        {"tag_name":"v2.0.0-rc.10","draft":false,"prerelease":true},
        {"tag_name":"v2.0.0+z","draft":false,"prerelease":false},
        {"tag_name":"v2.0.0+a","draft":false,"prerelease":false}
    ]"#;
    let source = source(LATEST);
    for (local, status) in [(Version::new(2, 0, 0), "current"), (Version::new(2, 1, 0), "local_newer")] {
        let report = list_report(&source, (&local, true), [Ok(page(200, releases))])?;
        assert_eq!(report, json!({"tag": "v2.0.0+a", "status": status, "page": PAGE}));
    }
    Ok(())
}

#[test]
fn preview_distinguishes_absent_uncomparable_and_incomplete_results() -> io::Result<()> {
    let source = source(LATEST);
    let local = Version::new(1, 0, 0);
    // 草稿和空列表都没有公开标签；存在不可比较的公开标签则必须保留。
    for body in ["[]", r#"[{"draft":true}]"#] {
        let report = list_report(&source, (&local, true), [Ok(page(200, body))])?;
        assert_eq!(report, json!({"status": "unavailable"}));
    }
    let unknown = r#"[{"tag_name":"nightly","draft":false,"prerelease":true}]"#;
    let report = list_report(&source, (&local, true), [Ok(page(200, unknown))])?;
    assert_eq!(report, json!({"tag": "nightly", "status": "unknown", "prerelease": true, "page": PAGE}));
    // 没拿齐分页时，即使已经看到候选，也不能报告它是最高版本。
    let missing = Err(io::Error::other(ureq::Error::StatusCode(404)));
    assert!(list_report(&source, (&local, true), [missing]).unwrap_err().to_string().contains("404"));
    let failure = Err(io::Error::new(io::ErrorKind::ConnectionReset, "连接断开"));
    let partial = list_report(&source, (&local, true), [Ok(linked(ALPHA, NEXT)), failure]);
    assert_eq!(partial.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
    Ok(())
}
