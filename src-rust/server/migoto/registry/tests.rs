//! 通过替换资源内容检验新增 ID、旧别名和声明边界，不改进程全局缓存。
use super::*;
use crate::distribution::runtime;
use serde_json::{Value, json};

#[test]
fn extra_loader_uses_registered_protocol_and_own_id() -> anyhow::Result<()> {
    // 仅测试目录使用静态生命周期，与进程目录具有相同的引用语义。
    static CATALOG: LazyLock<io::Result<Registry>> = LazyLock::new(|| {
        let mut definitions: Value = runtime("loaders.toml")?;
        let mut loader = definitions["dx12"].clone();
        loader["importers"] = json!(["example"]);
        loader["source"] = json!("extra-package");
        loader["sequence"] = json!(0);
        definitions["extra-renderer"] = loader;
        Registry::checked(serde_json::from_value(definitions)?, runtime("loaderPolicy.toml")?)
    });
    let registry = CATALOG.as_ref().map_err(|e| invalid(e.to_string()))?;
    // 使用显示顺序第一项仍要保留自己的 ID，不能变成宿主模板里的默认项。
    let mode = registry.mode("extra-renderer").ok_or_else(|| invalid("缺少新增加载器"))?;
    assert_eq!(mode.protocol(), Protocol::Proxy);
    assert_eq!(mode.definition().source, "extra-package");
    assert_eq!(registry.ordered.first().map(String::as_str), Some(mode.folder()));
    assert_eq!(json!(mode), "extra-renderer");
    Ok(())
}

#[test]
fn rejects_ambiguous_or_unusable_anchors() -> anyhow::Result<()> {
    // 已发布游戏仍引用旧代理时，不能直接把受保护的缓存声明成另一种协议。
    let entries: Value = runtime("loaders.toml")?;
    let policy = || runtime::<Policy>("loaderPolicy.toml");
    for (field, value) in [
        ("slots", json!(["../outside"])),
        ("slots", json!(["d3d12.dll", "d3dx.ini", "mods"])),
        ("slots", json!(["d3d12.dll", "d3dx.ini", "mods", "shaderfixes", "MODS"])),
        ("pinField", json!("other.field")),
        ("importers", json!([])),
        ("graphicsApi", json!("")),
        ("required", json!(["same", "same"])),
        ("required", json!(["../unknown"])),
        ("source", entries["dx11"]["source"].clone()),
    ] {
        let mut edited = entries.clone();
        edited["dx12"][field] = value;
        assert!(Registry::checked(serde_json::from_value(edited)?, policy()?).is_err(), "{field}");
    }
    let minimal = || serde_json::from_value(json!({"minimal":entries["dx11"]}));
    assert!(Registry::checked(minimal()?, policy()?).is_err());
    // 新目录不必提供代理协议，但不能继续引用已移除的兼容来源。
    let mut independent = policy()?;
    independent.legacy_proxy = None;
    Registry::checked(minimal()?, independent)?;
    Ok(())
}
