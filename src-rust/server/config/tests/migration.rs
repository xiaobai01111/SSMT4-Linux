//! 对真实旧文件执行升级，校验未知字段、冲突处理和提交点前的失败路径。

use super::*;

/// 两种作用域既要读出 v1 的值，又要持久化为 v2，并保留未来才能识别的扩展字段。
#[test]
fn upgrades_global_and_game_files_once_without_losing_extensions() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let cases = [
        (Scope::Global, "locale=ja-JP", LANGUAGE, "ja-JP"),
        (Scope::Game("test"), "game_id=test\ndirectory=/游戏/a=b", INSTALL_DIR, "/游戏/a=b"),
    ];
    for (scope, legacy, key, value) in cases {
        let path = scope.path(&fixture.0.root)?;
        seed(&path, format!("version=1\n{legacy}\nopaque=  extra==  \n"))?;
        let fields = fixture.0.load(scope)?;
        assert_eq!(fields[key], value);
        assert_eq!(fields["opaque"], "  extra==  ");
        let current = fs::read_to_string(&path)?;
        assert!(current.starts_with("version=2\n"));
        assert!(current.contains(&format!("{key}={value}\n")));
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
    let fixture = Fixture::new()?;
    for (original, reason) in [
        ("version=1\nlocale=ja\nlanguage=de\n", "迁移冲突"),
        ("version=1\nlocale=invalid!\n", "language"),
        ("version=3\nlocale=de\n", "版本"),
    ] {
        seed(&fixture.global(), original)?;
        let error = fixture.0.load(Scope::Global).unwrap_err();
        assert!(error.to_string().contains(reason));
        let preserved = fs::read_to_string(fixture.global())?;
        assert_eq!(preserved, original);
    }
    seed(&fixture.global(), "version=1\nlocale=de\nlanguage=de\n")?;
    let merged = fixture.0.load(Scope::Global)?;
    assert_eq!(merged[LANGUAGE], "de");
    assert!(!merged.contains_key("locale"));
    Ok(())
}

/// 迁移与同一次编辑共用一个提交点；校验或写盘失败都必须保留 v1 原件。
#[test]
fn failed_upgrade_can_be_retried_from_the_original() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let path = fixture.global();
    let legacy = "version=1\nlocale=fr\n";
    seed(&path, legacy)?;
    let invalid = fixture.0.save(Scope::Global, |fields| {
        fields.insert(LANGUAGE.into(), "".into());
    });
    assert!(invalid.is_err());
    // 在制造暂存故障前先核对文件，防止无效编辑单独提交了版本升级。
    let after_edit = fs::read_to_string(&path)?;
    assert_eq!(after_edit, legacy);
    let stage = path.with_added_extension("tmp");
    fs::create_dir(&stage)?;
    assert!(fixture.0.load(Scope::Global).is_err());
    // 存在完整的旧数据时，仅版本号不变还不足以证明未丢失字段。
    let unchanged = fs::read_to_string(&path)?;
    assert_eq!(unchanged, legacy);
    // 解除真实 I/O 故障后，首次成功的迁移使用此前保留的 fr。
    fs::remove_dir(stage)?;
    assert_eq!(fixture.0.load(Scope::Global)?[LANGUAGE], "fr");
    Ok(())
}
