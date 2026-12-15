//! 对照不同发布世代的活动配置和一份更换来源 ID 的新声明。
use super::*;

// 整数 1 允许只发布导航；后继版本要求原有端点字段无缺漏。
const LEGACY: &str = "version=1
[games.test]
gamebanana=42
websites.Site='https://example.org/'
";

#[test]
fn old_active_manifest_retains_bookmarks_without_exposing_missing_capabilities() -> io::Result<()> {
    let sources = Catalog::load(LEGACY.as_bytes())?.game("test");
    assert!(!sources.available && sources.providers.is_empty());
    assert_eq!(sources.websites["Site"], "https://example.org/");
    for release in ["2", "\"1.0.0\""] {
        assert!(version(LEGACY.replacen("version=1", &format!("version={release}"), 1).as_bytes()).is_err());
    }
    Ok(())
}

// 使用与协议名称无关的来源 ID，避免固定来源分支也能通过。
const REGISTRY: &str = r#"
version="1.1.0"
[[providers]]
id="fixture-catalog"
name="Fixture catalog"
[providers.api]
protocol="gamebanana-v11"
feed_url="https://public.example/games/{game}"
search_url="https://public.example/search"
details_url="https://public.example/details/{item}"
website_url="https://public.example/mods/{item}"
file_url="https://public.example/files/{file}"
download_hosts=["public.example"]

[games.test]
providers.fixture-catalog=42
"#;

#[test]
fn selects_id_declared_by_registry_with_protocol_specific_game_binding() -> io::Result<()> {
    let sources = Catalog::load(REGISTRY.as_bytes())?.game("test");
    let provider = Provider::try_from("fixture-catalog".to_owned()).unwrap();
    let undeclared = Provider::try_from("gamebanana".to_owned()).unwrap();
    assert!(sources.available);
    assert!(matches!(sources.select(&provider)?.api()?, Api::GameBanana(_, 42)));
    assert!(sources.select(&undeclared).is_err());
    // 每次只破坏一项声明，从而验证失败来自该字段的约束。
    for (old, new) in [
        ("providers.fixture-catalog", "providers.undeclared"),
        ("=42", "='string'"),
        ("gamebanana-v11", "unsupported"),
        ("fixture-catalog\"\nname", "constructor\"\nname"),
        ("name=\"Fixture catalog\"", "name=\"Fixture catalog\"\ngrant_scheme=\"permit\""),
    ] {
        assert!(version(REGISTRY.replace(old, new).as_bytes()).is_err());
    }
    Ok(())
}

#[test]
fn previous_release_retains_only_public_website_bookmarks() -> io::Result<()> {
    // 用同一组合法端点切换成上一代格式，排除协议字段本身无效。
    let old_release = REGISTRY.replace(
        "version=\"1.1.0\"\n[[providers]]\nid=\"fixture-catalog\"\nname=\"Fixture catalog\"\n[providers.api]\nprotocol=\"gamebanana-v11\"",
        "version=\"1.0.0\"\n[gamebanana]",
    ).replace("providers.fixture-catalog=42", "gamebanana=42\nwebsites.Forum='https://public.example/mods'");
    let sites = Catalog::load(old_release.as_bytes())?.game("test");
    assert!(!sites.available);
    // 版本检查能在已有用户档案中明确提示更新，同时保留原站链接。
    assert_eq!(sites.websites["Forum"], "https://public.example/mods");
    // 在旧清单上不能借用内置端点。
    assert!(sites.select(&Provider::try_from("gamebanana".to_owned()).unwrap()).is_err());
    Ok(())
}
