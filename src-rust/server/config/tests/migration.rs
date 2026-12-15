//! 对真实旧文件执行升级，校验未知字段、冲突处理和提交点前的失败路径。

use super::*;

/// 两种作用域既要读出 v1 的值，又要持久化为 v2，并保留未来才能识别的扩展字段。
#[test]
fn upgrades_global_and_game_files_once_without_losing_extensions() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fs::create_dir(fixture.0.root.join("games"))?;
    let cases = [
        (Scope::Global, fixture.global(), "locale=ja-JP", LANGUAGE, "ja-JP"),
        (Scope::Game("test"), fixture.0.root.join("games/test.conf"), "game_id=test\ndirectory=/游戏/a=b", INSTALL_DIR, "/游戏/a=b"),
    ];
    // 同一种升级规则不能把游戏专有的目录字段错误应用到全局文档。
    for (scope, path, legacy, key, value) in cases {
        seed(&path, format!("version=1\n{legacy}\nopaque=  extra==  \n"))?;
        let fields = fixture.0.load(scope)?;
        assert_eq!(fields[key], value);
        assert_eq!(fields["opaque"], "  extra==  ");
        let current = fs::read_to_string(&path)?;
        assert!(current.starts_with("version = 3\n"));
        assert_eq!(toml::from_str::<toml::Table>(&current).map_err(io::Error::other)?[key].as_str(), Some(value));
        // 第二次加载仅验证并读出原值，不应再次替换文件。
        let inode = fs::metadata(&path)?.ino();
        assert_eq!(fixture.0.load(scope)?, fields);
        assert_eq!(fs::metadata(&path)?.ino(), inode);
    }
    Ok(())
}

/// 相同的新旧键可合并；冲突值、非法旧值和未知版本均保留原文件供用户处理。
#[test]
fn rejects_ambiguous_or_invalid_migrations() -> io::Result<()> {
    // 每次重用同一路径并记录新的 inode，确保失败不会落盘迁移后的半成品。
    let fixture = Fixture::new()?;
    let path = fixture.global();
    for (original, reason) in [
        ("version=1\nlocale=ja\nlanguage=de\n", "迁移冲突"),
        ("version=1\nlocale=invalid!\n", "language"),
        ("version=3\nlocale=de\n", "版本"),
    ] {
        seed(&path, original)?;
        let inode = fs::metadata(&path)?.ino();
        let error = fixture.0.load(Scope::Global).unwrap_err();
        assert!(error.to_string().contains(reason));
        assert_eq!(fs::read_to_string(&path)?, original);
        assert_eq!(fs::metadata(&path)?.ino(), inode);
    }
    seed(&path, "version=1\nlocale=de\nlanguage=de\n")?;
    let merged = fixture.0.load(Scope::Global)?;
    assert_eq!(merged[LANGUAGE], "de");
    assert!(!merged.contains_key("locale"));
    Ok(())
}

/// 无效编辑不能单独提交版本升级；使用保留的 v1 原件重试时，碰撞的兄弟路径不妨碍升级。
#[test]
fn rejected_v1_edit_can_be_retried_with_colliding_siblings() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let path = fixture.global();
    let scope = Scope::Global;
    let legacy = "version=1\nlocale=fr\n";
    // 保存会先在内存中升级，只有编辑通过验证之后才能替换 v1 原件。
    with_colliding_siblings(&path, |_| {
        seed(&path, legacy)?;
        let inode = fs::metadata(&path)?.ino();
        let invalid = fixture.0.save(scope, |fields| {
            fields.insert(LANGUAGE.into(), "".into());
        });
        assert!(invalid.is_err());
        assert_eq!(fs::read_to_string(&path)?, legacy);
        assert_eq!(fs::metadata(&path)?.ino(), inode);

        assert_eq!(fixture.0.load(scope)?[LANGUAGE], "fr");
        let current = fs::read_to_string(&path)?;
        assert!(current.starts_with("version = 3\n"));
        assert!(current.contains("language = \"fr\"\n"));
        Ok(())
    })
}
