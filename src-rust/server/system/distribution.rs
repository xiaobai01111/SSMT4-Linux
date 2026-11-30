//! 只读取一份 os-release，解析赋值和引号，文件中的字符串始终作为数据处理。

use super::{Detection, Distribution};
use std::{fs, io, path::Path};

/// 双引号内只有 shell 规定的几个字符接受反斜杠转义，其余反斜杠需要保留。
fn push_escape(value: &mut String, next: Option<char>, quoted: bool) -> Result<(), &'static str> {
    let ch = next.ok_or("反斜杠后缺少字符")?;
    if quoted && !matches!(ch, '\\' | '"' | '$' | '\x60') {
        value.push('\\');
    }
    value.push(ch);
    Ok(())
}

/// 遇到未转义的空格时只接受行尾空白，避免把多段赋值误当成一个值。
fn unescape_value(raw: &str, quoted: bool) -> Result<String, &'static str> {
    let mut value = String::new();
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => push_escape(&mut value, chars.next(), quoted)?,
            '"' => return Err("不支持拼接引号"),
            '\'' if !quoted => return Err("不支持拼接引号"),
            ch if !quoted && ch.is_whitespace() => {
                return chars.as_str().trim().is_empty().then_some(value).ok_or("含空格的值需要引号或转义");
            }
            _ => value.push(ch),
        }
    }
    Ok(value)
}

/// 单引号里的反斜杠是普通字符；空值保留为缺失字段。
fn value(raw: &str) -> Result<String, &'static str> {
    let Some(quote @ ('"' | '\'')) = raw.chars().next() else {
        return unescape_value(raw, false);
    };
    // 只剥去最外层匹配的引号，引号之间的空格原样保留。
    let inside = raw[1..].trim_end().strip_suffix(quote).ok_or("引号未闭合")?;
    if quote == '"' {
        return unescape_value(inside, true);
    }
    if inside.contains('\'') {
        return Err("不支持拼接引号");
    }
    Ok(inside.to_owned())
}

/// 字段名遵循环境变量的命名规则，发行版 ID 使用 os-release 约定的小写字符集。
fn valid_id(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

fn assignment(line: &str) -> Result<(&str, Option<String>), &'static str> {
    let (key, raw) = line.split_once('=').ok_or("缺少等号")?;
    let mut chars = key.bytes();
    let first = chars.next().is_some_and(|b| b == b'_' || b.is_ascii_alphabetic());
    if !first || !chars.all(|b| b == b'_' || b.is_ascii_alphanumeric()) {
        return Err("字段名无效");
    }
    // 将 NAME="" 等空值留给身份判断，不能给缺失字段补造来源。
    let decoded = value(raw)?;
    if key == "ID" && !valid_id(&decoded) {
        return Err("系统 ID 含无效字符");
    }
    Ok((key, (!decoded.is_empty()).then_some(decoded)))
}

/// 只记录公开的身份字段，其他合法字段（如支持链接）不会影响解析。
fn apply_line(distro: &mut Distribution, line: &str) -> Result<(), &'static str> {
    let (key, field) = assignment(line)?;
    let target = match key {
        "ID" => &mut distro.id,
        "NAME" => &mut distro.name,
        "VERSION" => &mut distro.version,
        "VERSION_ID" => &mut distro.version_id,
        "PRETTY_NAME" => &mut distro.pretty_name,
        _ => return Ok(()),
    };
    *target = field;
    Ok(())
}

/// 文件有重复键时后者覆盖前者。缺少身份字段时保留未知状态。
fn parse_release(text: &str) -> Result<Detection<Distribution>, String> {
    let mut distro = Distribution::default();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        apply_line(&mut distro, line).map_err(|e| format!("第 {} 行 {e}", index + 1))?;
    }
    // 单独出现 VERSION 只能说明有版本字段，不能确定它属于哪个系统。
    if [&distro.id, &distro.name, &distro.pretty_name].iter().all(|field| field.is_none()) {
        return Ok(Detection::Unknown("os-release 缺少发行版身份字段".into()));
    }
    Ok(Detection::Detected(distro))
}

/// 解析错误归入当前文件，I/O 错误保留类别，以便调用方识别缺失。
fn read_release(path: &Path) -> io::Result<Detection<Distribution>> {
    let text = fs::read_to_string(path)?;
    Ok(parse_release(&text).unwrap_or_else(|e| Detection::Error(format!("{}: {e}", path.display()))))
}

/// 首选文件的编码、语法和权限错误都携带原路径返回，只有缺失允许回退。
pub(super) fn detect(primary: &Path, fallback: &Path) -> Detection<Distribution> {
    for path in [primary, fallback] {
        match read_release(path) {
            Ok(report) => return report,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Detection::Error(format!("{}: {e}", path.display())),
        }
    }
    Detection::Unavailable("两处 os-release 均不存在".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一行内分别覆盖引用、保留反斜杠和转义空格，确认没有对字符串二次解码。
    #[test]
    fn reads_quoted_escaped_and_missing_fields() {
        let input = "# info\nID=old\nID=test\nNAME='A\\B'\nPRETTY_NAME=\"A \\\"B\\\" \\$5 \\\\ \\q\"\nVERSION=one\\ two\n";
        let Ok(Detection::Detected(d)) = parse_release(input) else { panic!("有效文件应包含发行版") };
        assert_eq!(d.id.as_deref(), Some("test"));
        assert_eq!(d.name.as_deref(), Some("A\\B"));
        assert_eq!(d.pretty_name.as_deref(), Some("A \"B\" $5 \\ \\q"));
        assert_eq!(d.version.as_deref(), Some("one two"));
        assert_eq!(d.version_id, None);
        assert!(matches!(parse_release("VERSION=1\nID=\n"), Ok(Detection::Unknown(_))));
    }

    /// 展示版本和机器可读版本具有不同语义，文件中的额外字段也应被接受。
    #[test]
    fn keeps_version_labels_separate_from_machine_versions() {
        let actual = parse_release("ID=demo\nVERSION_ID=3\nVERSION='3 stable'\nAUX=extra");
        assert!(
            matches!(actual, Ok(Detection::Detected(d)) if d.version_id.as_deref() == Some("3") && d.version.as_deref() == Some("3 stable"))
        );
    }

    /// 第二行的错误不得被第一行已解析的有效 ID 掩盖。
    #[test]
    fn rejects_broken_assignments_with_line_numbers() {
        for bad in ["not-an-assignment", "ID=A/B", "NAME='bad", "NAME=\"a\"\"b\"", "NAME=bad\\", "1ID=x"] {
            let message = parse_release(&format!("ID=x\n{bad}")).expect_err("无效行");
            assert!(message.contains("第 2 行"));
        }
        // 配置文件的内容不能触发变量或命令展开。
        assert_eq!(value("'$(touch marker)'"), Ok("$(touch marker)".into()));
    }

    /// 两个文件并存时只采信首选文件；损坏的首选文件也不得被回退覆盖。
    #[test]
    fn falls_back_only_when_primary_is_absent() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let primary = temp.path().join("etc-release");
        let fallback = temp.path().join("usr-release");
        assert!(matches!(detect(&primary, &fallback), Detection::Unavailable(_)));
        fs::write(&fallback, "ID=fallback")?;
        assert!(matches!(detect(&primary, &fallback), Detection::Detected(d) if d.id.as_deref() == Some("fallback")));
        fs::write(&primary, "NAME=preferred")?;
        assert!(matches!(detect(&primary, &fallback), Detection::Detected(d) if d.id.is_none()));
        // 非 UTF-8 文件应指向损坏的路径，方便区分身份未知与读取失败。
        let invalid_utf8 = fs::write(&primary, [0xff]);
        invalid_utf8?;
        assert!(matches!(detect(&primary, &fallback), Detection::Error(e) if e.contains("etc-release")));
        Ok(())
    }
}
