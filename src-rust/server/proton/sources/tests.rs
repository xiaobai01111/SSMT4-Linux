//! 用固定发布响应覆盖分页、安装包和校验文件的匹配。
//! 所有用例在 Linux 任意架构上验证夹具的 x86_64 附件规则。

use super::{Config, Sources, remote::Reply};
use serde_json::{Value, json, to_vec};
use std::{
    io,
    sync::atomic::{AtomicUsize, Ordering},
};
use url::Url;

// 固定来源和响应一起维护，外部分发清单升级不改变协议用例。
const FIXTURE: &[u8] = br#"version = "1.1.0"

[api]
github_releases = "https://github.example.test/mirror/repos"
forgejo_releases = "https://{host}/service/api/repos/"

[[sources]]
id = "ge-proton"
name = "GE fixture"
provider = "github_releases"
repo = "fixture/proton-ge"
assets.x86_64 = ["{tag}-x86_64.tar.gz", "{tag}.tar.gz"]

[[sources]]
id = "sarek"
name = "Sarek fixture"
provider = "github_releases"
repo = "fixture/Proton-Sarek"
assets.x86_64 = ["{tag}.tar.gz"]

[[sources]]
id = "sarek-async"
name = "Sarek Async fixture"
provider = "github_releases"
repo = "fixture/Proton-Sarek"
assets.x86_64 = ["{tag}-async.tar.gz"]

[[sources]]
id = "dw"
name = "DW fixture"
provider = "forgejo_releases"
host = "forgejo.example.test"
repo = "fixture/dwproton"
package_type = "binary"
assets.x86_64 = ["{tag}-x86_64.tar.xz", "{tag}.tar.xz"]
"#;

fn sample(tag: &str, id: u64, assets: &[&str]) -> Value {
    // 附件顺序决定夹具的 ID，同一发布里的普通版和 Async 版可各自选择。
    let assets = assets.iter().enumerate().map(|(index, name)| {
        json!({"id": index + 1, "name": name, "size": 100,
            "browser_download_url": format!("https://example.test/{name}")})
    });
    json!({"id": id, "tag_name": tag, "draft": false, "prerelease": false,
        "assets": assets.collect::<Vec<_>>()})
}

fn reply(rows: &Value, last_page: bool) -> io::Result<Reply> {
    // 夹具单独指定分页结束标志，便于覆盖响应缺少 Link 的情形。
    Ok(Reply { body: to_vec(rows)?, last_page })
}

#[test]
fn release_providers_use_their_listing_urls_and_asset_patterns() -> io::Result<()> {
    let config = Config::load(FIXTURE)?;
    assert_eq!(config.sources.len(), 4);
    // 新清单的两个平台分别使用自己的 API 域名、路径和分页键。
    for source in &config.sources {
        assert!(!source.patterns("x86_64")?.is_empty());
        let url = config.project(source)?.listing(source.limit()?)?.url;
        let actual = (url.host_str(), url.query());
        assert_eq!(actual, fixture_endpoint(&source.id));
    }
    Ok(())
}

fn fixture_endpoint(id: &str) -> (Option<&'static str>, Option<&'static str>) {
    if id == "dw" {
        return (Some("forgejo.example.test"), Some("limit=100"));
    }
    (Some("github.example.test"), Some("per_page=100"))
}

#[test]
fn components_need_active_api_for_fresh_queries_and_cached_links() -> io::Result<()> {
    let calls = AtomicUsize::new(0);
    let fetch = |_: &Url, _| {
        calls.fetch_add(1, Ordering::Relaxed);
        reply(&json!([]), true)
    };
    for (component, provider) in [("proton", "github_releases"), ("dxvk", "gitlab_releases"), ("vkd3d", "forgejo_releases")] {
        let entry = format!(
            "[[sources]]\nid='{component}'\nprovider='{provider}'\nhost='sample.test'\nrepo='org/tool'\nassets.x86_64=['{{tag}}.zip']"
        );
        let valid = format!("version=1\n[api]\n{provider}='https://sample.test/api'\n{entry}");
        let config = Config::load(valid.as_bytes())?;
        assert!(config.downloadable(component)?);
        // 查询、按附件重新解析和从缓存签发下载三条路径都必须拒绝。
        for api in
            ["", "[api]", &format!("[api]\n{provider}='http://insecure.test'"), &format!("[api]\n{provider}='https://sample.test/{{tag}}'")]
        {
            let data = format!("version=1\n{api}\n{entry}");
            let config = Config::load(data.as_bytes())?;
            assert_eq!(config.listed_policy(component)?, Some(true));
            let error = config.downloadable(component).unwrap_err().to_string();
            assert!(error.contains(&format!("api.{provider}")));
            assert_eq!(error.contains("[api]"), api.is_empty());
            let sources = Sources::new(config, "x86_64", &fetch);
            let rows = sources.list(&Default::default())?;
            assert_eq!(rows[0].error.as_deref(), Some(error.as_str()));
            assert!(sources.resolve(&format!("{component}.1.1"), unexpected_head).is_err_and(|e| e.to_string() == error));
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn forgejo_rejects_wrong_host_slots() -> io::Result<()> {
    let original = std::str::from_utf8(FIXTURE).unwrap();
    // 错位和重复字段不可被 URL 归一化吞掉，也不能将其它服务当作发行 API。
    for address in ["https://sample.test/{host}", "https://{host}/{host}", "https://{host}/x/../api", "https://sample.test/%7Bhost%7D"] {
        let config = Config::load(original.replace("https://{host}/service/api/repos/", address).as_bytes())?;
        assert!(config.downloadable("dw").is_err_and(|error| error.to_string().contains("api.forgejo_releases")));
        assert!(config.downloadable("sarek")?);
    }
    Ok(())
}

#[test]
fn invalid_explicit_root_never_queries_a_legacy_or_untrusted_address() -> io::Result<()> {
    for entry in ["", "github_releases='http://mirror.test/api'", "github_releases='https://token@mirror.test/api'"] {
        let data = format!(
            "version='1.1.0'\n[api]\n{entry}\n[[sources]]\nid='mirror'\nprovider='github_releases'\nrepo='owner/project'\n\
             assets.x86_64=['{{tag}}.tar.gz']"
        );
        // 不完整的新配置不能悄悄换回历史来源；非 HTTPS 或包含凭据的地址也不能进入请求。
        let fetch = |_: &Url, _| panic!("无效端点不得发起发行查询");
        let sources = Sources::new(Config::load(data.as_bytes())?, "x86_64", &fetch);
        let rows = sources.list(&Default::default())?;
        assert!(rows[0].error.is_some());
        assert!(sources.resolve("mirror.11.17", unexpected_head).is_err());
    }
    Ok(())
}

fn unexpected_head(_: &Url) -> io::Result<ureq::http::HeaderMap> {
    panic!("只有 GitLab 会请求仓库文件元数据")
}

#[test]
fn variants_share_a_paginated_catalog_and_a_failed_source_is_isolated() -> io::Result<()> {
    let mut config = Config::load(FIXTURE)?;
    config.sources.retain(|source| matches!(source.id.as_str(), "sarek" | "sarek-async" | "dw"));
    // 计数与模拟上游的页码绑定，若两个变体分开发请求，页码会失去对应。
    let calls = AtomicUsize::new(0);
    let fetch = |url: &Url, _| {
        if url.host_str() == Some("forgejo.example.test") {
            return Err(io::Error::other("offline"));
        }
        sarek_page(url, calls.fetch_add(1, Ordering::Relaxed))
    };
    let sources = Sources::new(config, "x86_64", &fetch);
    let families = sources.list(&Default::default())?;
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    // 一个来源失败时保留其错误，其他来源仍可按 TOML 顺序列出可用包。
    // 同一发布 ID 下的两个变体必须保留不同的附件 ID。
    assert_eq!(families[0].versions[0].id, "sarek.20.1");
    assert_eq!(families[1].versions[0].id, "sarek-async.20.2");
    assert_eq!(families[0].versions[1].version, "older");
    assert_eq!(families[0].versions.len(), 2);
    assert!(families[0].versions[0].prerelease);
    assert_eq!(families[2].error.as_deref(), Some("offline"));
    // 五分钟后只查询离线仓库，两个成功变体仍保留第一次获取的时间和附件。
    let retries = AtomicUsize::new(0);
    let recover = |url: &Url, _| {
        assert_eq!(url.host_str(), Some("forgejo.example.test"));
        retries.fetch_add(1, Ordering::Relaxed);
        reply(&json!([]), true)
    };
    let fresh = families.iter().filter(|f| f.error.is_none()).map(|f| f.id.clone()).collect();
    let rows = Sources::new(sources.config, "x86_64", &recover).list(&fresh)?;
    assert_eq!(retries.load(Ordering::Relaxed), 1);
    assert_eq!(rows[2].id, "dw");
    assert!(rows[2].error.is_none());
    Ok(())
}

fn sarek_page(url: &Url, page: usize) -> io::Result<Reply> {
    let query = url.query();
    assert_eq!(url.host_str(), Some("github.example.test"));
    assert_eq!(url.path(), "/mirror/repos/fixture/Proton-Sarek/releases");
    assert_eq!(query, Some(format!("per_page=100&page={}", page + 1).as_str()));
    let mut first = sample("Sarek9", 20, &["Sarek9.tar.gz", "Sarek9-async.tar.gz"]);
    first["prerelease"] = json!(true);
    let mut draft = sample("draft", 19, &["draft.tar.gz"]);
    draft["draft"] = json!(true);
    // 第二页部分重复且缺少 Link，继续到空页。草稿不进入列表。
    match page {
        0 => reply(&json!([first]), false),
        1 => reply(&json!([first, draft, sample("older", 18, &["older.tar.gz"])]), false),
        _ => reply(&json!([]), false),
    }
}

#[test]
fn resolving_a_replaced_asset_fails_before_fetching_its_checksum() -> io::Result<()> {
    let fetch = |url: &Url, _| {
        assert_eq!(url.host_str(), Some("github.example.test"));
        assert_eq!(url.path(), "/mirror/repos/fixture/Proton-Sarek/releases/20");
        // 上游重传了相同文件名的包；
        // 它的 ID 已经不等于用户选中的 2。
        let replaced = sample("Sarek9", 20, &["Sarek9-async.tar.gz"]);
        reply(&replaced, false)
    };
    let error = Sources::new(Config::load(FIXTURE)?, "x86_64", &fetch).resolve("sarek-async.20.2", unexpected_head).err();
    assert!(error.is_some_and(|e| e.to_string().contains("附件已变化")));
    Ok(())
}

#[test]
fn metadata_and_sidecar_outages_reach_the_worker_without_losing_their_type() -> io::Result<()> {
    for fail_detail in [true, false] {
        let fetch = |url: &Url, _| {
            // 详情能读取时，再让独立域名上的校验文件断开；
            // 两者都发生在创建归档传输之前。
            if !fail_detail && url.host_str() == Some("forgejo.example.test") {
                return reply(&sample("DW-Proton", 20, &["DW-Proton.tar.xz", "sha512sums"]), false);
            }
            Err(io::Error::other(ureq::Error::Io(io::ErrorKind::ConnectionReset.into())))
        };
        // 保留底层 I/O 分类，下载工作器才会把这种中断当成可重试错误。
        let result = Sources::new(Config::load(FIXTURE)?, "x86_64", &fetch).resolve("dw.20.1", unexpected_head);
        assert!(result.is_err_and(|error| super::temporary(&error).is_some()));
    }
    Ok(())
}

#[test]
fn sidecar_matches_the_archive_and_accepts_sha512() -> io::Result<()> {
    // Forgejo 上的发布既可以逐包附摘要，也可以共用一个 sha512sums。
    for attachment in ["DW-Proton.sha512sum", "sha512sums"] {
        verify_sidecar(attachment)?;
    }
    Ok(())
}

fn verify_sidecar(attachment: &str) -> io::Result<()> {
    let digest = "a".repeat(128);
    let fetch = |url: &Url, limit| dw_reply(url, limit, (&digest, attachment));
    let release = Sources::new(Config::load(FIXTURE)?, "x86_64", &fetch).resolve("dw.20.1", unexpected_head)?;
    // 安装地址仍指向归档，校验文件只提供摘要。
    assert_eq!(release.url, "https://example.test/DW-Proton.tar.xz");
    assert_eq!(serde_json::to_value(&release.checksum)?, digest);
    // 上游缺少发布时间时仍应能选择并解析该版本。
    assert!(release.info.published.is_empty());
    Ok(())
}

fn dw_reply(url: &Url, limit: u64, (digest, attachment): (&str, &str)) -> io::Result<Reply> {
    // Forgejo 提供发布详情，附件可放在独立域名。
    if url.host_str() == Some("forgejo.example.test") {
        assert_eq!(url.path(), "/service/api/repos/fixture/dwproton/releases/20");
        let published = sample("DW-Proton", 20, &["DW-Proton.tar.xz", attachment]);
        return reply(&published, false);
    }
    assert_eq!(url.path(), format!("/{attachment}"));
    assert_eq!(limit, 16384);
    // 同一附件的校验文件可以列有多个归档，必须选择匹配的摘要。
    let text = format!("{}  wrong.tar.xz\n{digest} *./DW-Proton.tar.xz\n", "b".repeat(128));
    Ok(Reply { body: text.into_bytes(), last_page: false })
}

#[test]
fn inline_sha256_avoids_an_extra_request_and_uses_architecture_preference() -> io::Result<()> {
    let digest = "A".repeat(64);
    let fetch = |url: &Url, _| {
        assert_eq!(url.host_str(), Some("github.example.test"));
        assert_eq!(url.path(), "/mirror/repos/fixture/proton-ge/releases/20");
        // 带架构后缀的归档优先于兼容旧发布的通用名称。
        let mut published = sample("GE", 20, &["GE.tar.gz", "GE-x86_64.tar.gz"]);
        published["assets"][1]["digest"] = json!(format!("sha256:{digest}"));
        reply(&published, false)
    };
    // 只有发布详情请求符合上面的路径，额外请求校验文件会让测试失败。
    let release = Sources::new(Config::load(FIXTURE)?, "x86_64", &fetch).resolve("ge-proton.20.2", unexpected_head)?;
    assert_eq!(release.url, "https://example.test/GE-x86_64.tar.gz");
    assert_eq!(release.info.family_id.as_deref(), Some("ge-proton"));
    assert_eq!(
        // 上游内联摘要可使用大写，任务记录使用规范的小写值。
        serde_json::to_value(&release.checksum)?,
        digest.to_ascii_lowercase()
    );
    Ok(())
}

#[test]
fn source_only_policy_uses_repository_identity_and_fails_before_network() -> io::Result<()> {
    // 显示名和 ID 都与分发模板不同，仍能按完整旧仓库身份识别 WineHQ。
    let legacy = "version=1\n[[sources]]\nid='renamed'\nprovider='forgejo_releases'\nhost='Codeberg.org'\nrepo='vkd3d/vkd3d'\n";
    // 显式 binary 也可以覆盖历史默认；
    // 同名项目在别的仓库不应误判。
    for (manifest, expected) in [
        (legacy.replace("vkd3d/vkd3d", "owner/vkd3d"), true),
        (format!("{legacy}package_type='binary'\n"), true),
        (legacy.to_owned(), false),
    ] {
        assert_eq!(Config::load(manifest.as_bytes())?.listed_policy("renamed")?, Some(expected));
    }
    let config = Config::load(legacy.as_bytes())?;
    let fetch = |_: &Url, _| panic!("源码安装不得请求发布或包体");
    let error = Sources::new(config, "x86_64", &fetch).resolve("renamed.1.2", unexpected_head).err().expect("源码不可安装");
    assert!(error.to_string().contains("仅提供源码"));
    Ok(())
}

#[test]
fn invalid_package_type_is_a_per_source_error() -> io::Result<()> {
    // 非字符串与未知字符串都是来源级配置错误，不等同于无二进制附件。
    for field in ["23", "'sources'"] {
        let data = format!(
            "version=1\n[[sources]]\nid='bad'\npackage_type={field}\n[[sources]]\nid='good'\npackage_type='binary'\n[sources.assets]\n"
        );
        let config = Config::load(data.as_bytes())?;
        // 无本机附件无需访问网络；坏字段不能让相邻来源或整页消失。
        let fetch = |_: &Url, _| panic!("无附件的来源不应联网");
        let rows = Sources::new(config, "x86_64", &fetch).list(&Default::default())?;
        assert!(!rows[0].installable);
        assert!(rows[0].error.as_deref().unwrap_or_default().contains("package_type"));
        assert!(rows[1].installable && rows[1].error.is_none());
    }
    Ok(())
}
