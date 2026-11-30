//! 使用离线资源清单测试公开入口与凭据边界，不发网络请求。

use super::{
    Config, Description,
    api::api_request,
    config::{check_game, endpoint},
    decode_description,
};
use serde_json::json;
use std::io;
use ureq::{Body, http::Response};
use url::Url;

pub(super) fn config() -> Config {
    Config {
        search_url: "https://api.nexusmods.com/v3/mods/search".into(),
        details_url: "https://api.nexusmods.com/v3/games/{game}/mods/{item}".into(),
        files_url: "https://api.nexusmods.com/v3/mods/{item}/files".into(),
        versions_url: "https://api.nexusmods.com/v3/mod-files/{file}/versions".into(),
        download_url: "https://api.nexusmods.com/v3/games/{game}/mod-file-versions/{file}/download-link".into(),
        website_url: "https://www.nexusmods.com/games/{game}/mods/{item}".into(),
        download_hosts: vec!["*.nexus-cdn.com".into(), "mirror.example.net".into()],
    }
}

#[test]
fn api_key_is_sensitive_and_origin_bound() -> io::Result<()> {
    let config = config();
    config.validate()?;
    let api = endpoint(&config.search_url, &[])?;
    // 请求对象的调试输出以头值敏感标志为准。
    let authorized = api_request(&api, Some("example-test-key"))?.body(()).map_err(io::Error::other)?;
    let key = authorized.headers().get("apikey");
    assert!(key.is_some_and(|value| value.is_sensitive()));
    // 搜索允许匿名访问；未设置密钥时不能发送一个空凭据头。
    let anonymous = api_request(&api, None)?.body(()).map_err(io::Error::other)?;
    assert!(!anonymous.headers().contains_key("apikey"));
    let mirror = Url::parse("https://mirror.example.net/file").map_err(io::Error::other)?;
    assert!(api_request(&mirror, Some("example-test-key")).is_err());
    Ok(())
}

#[test]
fn cdn_policy_accepts_only_configured_https_hosts() -> io::Result<()> {
    let config = config();
    let cdn = Url::parse("https://la-premium.nexus-cdn.com/file?signature=%2F%2B").map_err(io::Error::other)?;
    // 用和下载时相同的 URL 合并规则处理相对 Location。
    let relative = cdn.join("/new-path?signature=%2F%2B").map_err(io::Error::other)?;
    let mirror = Url::parse("https://mirror.example.net/file").map_err(io::Error::other)?;
    // 允许正常的签名查询和同源相对跳转，不能因为防绕过而丢弃它们。
    assert!(config.allows_download(&cdn));
    assert!(config.allows_download(&relative));
    assert!(config.allows_download(&mirror));
    // 通配后缀不是裸域；应用也不能被 userinfo、非标准端口或 HTTP 降级绕过。
    for target in [
        "https://nexus-cdn.com/file",
        "https://nexus-cdn.com.invalid/file",
        "https://evilnexus-cdn.com/file",
        "https://a@la-premium.nexus-cdn.com/file",
        "https://la-premium.nexus-cdn.com:444/file",
        "http://la-premium.nexus-cdn.com/file",
        config.search_url.as_str(),
    ] {
        let target = cdn.join(target).map_err(io::Error::other)?;
        assert!(!config.allows_download(&target));
    }
    Ok(())
}

#[test]
fn resource_templates_preserve_path_boundaries() {
    // 不能通过伪造游戏名或预编码的点路径改变固定端点。
    assert!(check_game("../other-game").is_err());
    assert!(endpoint("https://key@api.nexusmods.com/v3/mods/search", &[]).is_err());
    assert!(endpoint("http://api.nexusmods.com/v3/mods/search", &[]).is_err());
    assert!(endpoint("https://api.nexusmods.com/v3/%2e%2e/search", &[]).is_err());
    // 占位符一旦不是完整路径段，即使替换后主机可信也必须拒绝。
    assert!(endpoint("https://api.nexusmods.com/v3/{game}-suffix", &[("{game}", "skyrim")]).is_err());
}

fn description_response(status: u16, body: &str) -> io::Result<Description> {
    // 使用同一资源网页模板验证站点，而不为测试开放额外域名。
    let website = endpoint(&config().website_url, &[("{game}", "skyrim"), ("{item}", "17")])?;
    let response = Response::builder().status(status).body(Body::builder().data(body.as_bytes().to_vec())).map_err(io::Error::other)?;
    decode_description(response, 17, &website)
}

#[test]
fn description_prefers_nexus_bbcode_and_accepts_missing_text() -> io::Result<()> {
    // data 信封内既可能有混合 BBCode/HTML 正文，也可能只有摘要。
    let full = r#"{"data":{"id":"23648089931793","game_scoped_id":"17","description":"[b]Author[/b]<br />Introduction","summary":"Short summary"}}"#;
    assert_eq!(description_response(200, full)?.description, "[b]Author[/b]<br />Introduction");
    let summary = r#"{"data":{"game_scoped_id":"17","description":null,"summary":"Short summary"}}"#;
    assert_eq!(description_response(200, summary)?.description, "Short summary");
    let empty = r#"{"data":{"game_scoped_id":"17","summary":""}}"#;
    // 空详情仍成功，与 HTTP 或身份错误分开。
    let detail = description_response(200, empty)?;
    assert!(detail.description.is_empty() && detail.images.is_empty());
    Ok(())
}

#[test]
fn description_rejects_wrong_scope_and_failed_response() -> io::Result<()> {
    // 空正文不掩盖身份不符、类型错误或站点的访问失败。
    for body in [r#"{"data":{"id":"17","game_scoped_id":"18"}}"#, r#"{"data":{"game_scoped_id":17}}"#] {
        assert!(description_response(200, body).is_err());
    }
    let response = description_response(404, r#"{"data":{"game_scoped_id":"17"}}"#);
    assert!(matches!(response, Err(error) if error.kind() == io::ErrorKind::NotFound));
    Ok(())
}

#[test]
fn description_uses_ordered_gallery_or_safe_primary() -> anyhow::Result<()> {
    let base = "https://images.nexusmods.com/mod-images/1704/t";
    let thumbnail = format!("{base}/med/26/first.png");
    let preview = format!("{base}/large/26/first.png");
    let second = format!("{base}/med/26/second.png");
    let first = json!({"thumbnail_url":thumbnail, "large_thumbnail_url":preview});
    let unsafe_row = json!({"thumbnail_url":"https://images.nexusmods.com.outside.example/unsafe.jpg"});
    // 有图库时不再插入首图，坏记录与坏大图分别视为缺失。
    let metadata = json!({"data":{
        "game_scoped_id":"17", "adult_content":false, "primary_image":first,
        "gallery_images":[null, unsafe_row, first, first, {"thumbnail_url":second, "large_thumbnail_url":42}]
    }});
    let images = description_response(200, &metadata.to_string())?.images;
    assert_eq!(
        serde_json::to_value(images)?,
        json!([
            {"thumbnail":thumbnail, "preview":preview}, {"thumbnail":second}
        ])
    );
    // 没有合规图库时仍可采用同站结构化首图，不依赖目录是否有封面。
    let metadata = json!({"data":{
        "game_scoped_id":"17", "adult_content":false, "primary_image":first,
        "gallery_images":[unsafe_row]
    }});
    let images = description_response(200, &metadata.to_string())?.images;
    assert_eq!(serde_json::to_value(images)?, json!([{"thumbnail":thumbnail, "preview":preview}]));
    Ok(())
}

#[test]
fn description_adult_or_unknown_uses_only_blurred_variants() -> anyhow::Result<()> {
    let thumbnail = "https://images.nexusmods.com/mod-images/1704/tb/med/26/first.png";
    let preview = "https://images.nexusmods.com/mod-images/1704/tb/large/26/first.png";
    let original = "https://staticdelivery.nexusmods.com/mods/1704/images/266-0-1477512662.png";
    let mut data = json!({
        "game_scoped_id":"17", "adult":false, "primary_image":{"url":original,"thumbnail_url":original},
        "gallery_images":[
            {"url":original,"thumbnail_url":original,"large_thumbnail_url":original,
             "blurred_thumbnail_url":thumbnail,"blurred_large_thumbnail_url":preview},
            {"url":original,"thumbnail_url":original,"blurred_thumbnail_url":"https://outside.example/unsafe.png"}
        ]
    });
    // 缺失、成人和错误类型都不能采用清晰字段，搜索的 adult 字段在这里也无效。
    for flag in [None, Some(json!(true)), Some(json!("false"))] {
        if let Some(flag) = flag {
            data["adult_content"] = flag;
        }
        let images = description_response(200, &json!({"data":data}).to_string())?.images;
        assert_eq!(serde_json::to_value(images)?, json!([{"thumbnail":thumbnail, "preview":preview}]));
    }
    // 整个图库类型不符时，首图也必须独立满足模糊图策略。
    data["gallery_images"] = json!(false);
    let detail = description_response(200, &json!({"data":data}).to_string())?;
    assert!(detail.images.is_empty());
    Ok(())
}
