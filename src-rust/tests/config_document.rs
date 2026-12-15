//! 不通过被测读取器检查实际落盘格式，避免读写双方同时回退到旧格式。
use std::io;

pub(crate) fn parse(text: &str) -> io::Result<toml::Table> {
    assert!(text.starts_with("version = 3\n"), "配置首行应声明 TOML 版本");
    let fields: toml::Table = toml::from_str(text).map_err(io::Error::other)?;
    assert_eq!(fields["version"].as_integer(), Some(3));
    // 仅版本使用整数，游戏归属和形似数值、布尔值的偏好均须保持字符串。
    for (key, value) in &fields {
        if key != "version" {
            assert!(value.is_str(), "字段 {key} 应为字符串");
        }
    }
    Ok(fields)
}
