//! 验证接口、加载和保存需对同一份非法输入给出一致的判断。

use super::*;

/// 保存失败可以附带路径，字段名和错误原因应与独立验证的结果一致。
#[test]
fn invalid_edits_report_the_field_and_preserve_the_file() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let cases = [
        (Scope::Global, "language", ""),
        (Scope::Global, "language", "zh--CN"),
        (Scope::Global, "bad key", "value"),
        (Scope::Global, "label", "a\nb"),
        (Scope::Global, "version", "9"),
        (Scope::Game("demo"), "install_dir", "relative/path"),
        (Scope::Game("demo"), "game_id", "other"),
    ];
    for (scope, key, value) in cases {
        let original = fixture.0.load(scope)?;
        let proposed = Settings::from([(key.into(), value.into())]);
        let error = Config::validate(scope, &proposed).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains(key));
        let failure = fixture.0.save(scope, |fields| fields.extend(proposed)).unwrap_err();
        assert!(failure.to_string().contains(&error.to_string()));
        // 同一作用域在下一次访问时仍需提供上次成功保存的完整设置。
        assert_eq!(fixture.0.load(scope)?, original);
    }
    Ok(())
}

/// 不允许编辑回调将已损坏的文件悄悄修复为默认值，调用者必须先获知错误。
#[test]
fn invalid_stored_fields_are_rejected_before_editing() -> io::Result<()> {
    let fixture = Fixture::new()?;
    for (contents, reason) in
        [("language=", "language"), ("label=x\nlabel=y", "重复"), ("game_id=elsewhere", "归属"), ("bad key=x", "bad key")]
    {
        // 从磁盘预置无效内容，可区分“载入时失败”和“编辑后验证失败”。
        let text = format!("version=2\n{contents}\n");
        seed(&fixture.global(), &text)?;
        let error = fixture.0.save(Scope::Global, |_| panic!("非法配置进入编辑回调")).unwrap_err();
        assert!(error.to_string().contains(reason));
        let unchanged = fs::read_to_string(fixture.global())?;
        assert_eq!(unchanged, text);
    }
    Ok(())
}

/// 安装路径可以在游戏安装之前设置，其字面值可包含空格、等号和非 ASCII 字符。
#[test]
fn game_directory_and_language_tags_round_trip() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let samples = [
        // 脚本和地区子标签都应保留大小写，保存不能擅自规范化用户输入。
        (Scope::Global, LANGUAGE, "zh-Hans-CN"),
        (Scope::Game("demo"), INSTALL_DIR, "/游戏/A = B"),
    ];
    for (scope, key, value) in samples {
        let saved = fixture.0.save(scope, |fields| {
            fields.insert(key.into(), value.into());
        })?;
        assert_eq!(saved[key], value);
        assert_eq!(fixture.0.load(scope)?, saved);
    }
    Ok(())
}

#[test]
fn legacy_content_only_changes_on_edit_and_toml_preserves_strings() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let live = fixture.global();
    let old = "version=2\nlanguage=en\nopaque= \"a#b\" = x\\y  \n";
    seed(&live, old)?;
    // 不因只读或空编辑改写旧文档或备份。
    let fields = fixture.0.load(Scope::Global)?;
    fixture.0.save(Scope::Global, |_| {})?;
    assert_eq!(fs::read_to_string(&live)?, old);
    let written = fixture.0.save(Scope::Global, |fields| {
        fields.insert(LANGUAGE.into(), "fr".into());
    })?;
    let contents = fs::read_to_string(&live)?;
    let document: toml::Table = toml::from_str(&contents).map_err(io::Error::other)?;
    assert_eq!(document["version"].as_integer(), Some(3));
    assert_eq!(document["opaque"].as_str(), Some(fields["opaque"].as_str()));
    assert_eq!(fixture.0.load(Scope::Global)?, written);
    // 不猜测错误类型或重复键，也不修复现场。
    for invalid in ["theme = 1", "language = 'en'\nlanguage = 'de'", "game_id = 'other'", "[unexpected]\nkey = 'x'"] {
        let text = format!("version = 3\n{invalid}\n");
        seed(&live, &text)?;
        assert!(fixture.0.load(Scope::Global).is_err());
        assert_eq!(fs::read_to_string(&live)?, text);
    }
    Ok(())
}
