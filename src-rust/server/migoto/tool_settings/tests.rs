//! 通过实际资源入口核对表单声明与启动端，虚构选项不应依赖任何具体游戏。
use super::*;
use serde_json::json;

#[test]
fn declared_options_render_without_coercing_values() -> io::Result<()> {
    let selected = json!({"input":false,"hunting":0});
    let expected = vec![("Input", vec![("input", "off".into())]), ("Hunting", vec![("hunting", "0".into())])];
    for protocol in [Protocol::Proxy, Protocol::Adapter] {
        // 同类模板复用原始类型和值映射，未选择的项不覆盖原有配置。
        assert_eq!(overrides(protocol, &selected)?, expected);
        assert!(overrides(protocol, &json!({}))?.is_empty());
        assert!(overrides(protocol, &json!({"input":"false"})).is_err());
    }
    Ok(())
}

#[test]
fn independent_forms_validate_names_and_values_before_rendering() -> anyhow::Result<()> {
    let mut declaration = json!({
        "protocols":["native"], "newline":"lf",
        "fields":[{"key":"sample","type":"toggle","default":false}],
        "preview":[{"section":"Example","key":"Option","field":"sample","values":{"true":"ok","false":"off"}}]
    });
    let inspect = |value| serde_json::from_value::<Tool>(value).map_err(io::Error::other)?.check();
    inspect(declaration.clone())?;
    // 额外的 INI 行和任意路径都没有解释语义。
    for (key, value) in [("section", "x]\n[Injected"), ("key", "x=y"), ("field", "notDeclared"), ("copy", "../settings.ini")] {
        let mut invalid = declaration.clone();
        invalid["preview"][0][key] = json!(value);
        assert!(inspect(invalid).is_err());
    }
    declaration["preview"][0]["values"]["true"] = json!("x\nY=z");
    assert!(inspect(declaration).is_err());
    Ok(())
}

#[test]
fn copies_remain_single_files_in_the_session() {
    // 只允许普通文件名。拒绝目录、设备名、盘符、跨目录名称和非配置文件。
    for name in ["../outside.ini", "C:/file.ini", "sub/extra.ini", "NUL.ini", ".ini", "run.exe", "file.INI\n"] {
        assert!(!paths::valid_copy(name));
    }
    assert!(paths::valid_copy("preview-copy.ini"));
}
