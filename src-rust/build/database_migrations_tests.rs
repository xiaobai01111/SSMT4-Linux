//! 用隔离目录生成清单，不更改源码目录、环境变量或数据库。
//! 这些测试验证构建时的文件选择；SQL 执行由运行时迁移测试覆盖。

use super::*;
use tempfile::tempdir;

#[test]
fn canonical_names_have_positive_i32_versions_and_ascii_descriptions() {
    assert_eq!(version("V1__create_table_2.sql"), Some(1));
    // 历史身份使用完整规范名称，等值数字与文件后缀的别名都不能通过。
    for name in [
        "V__empty_version.sql",
        "V0__zero.sql",
        "V01__padded.sql",
        "V+1__signed.sql",
        "U1__unversioned.sql",
        "V1__Upper.sql",
        "V1__.sql",
        "V1__x.sql.bak",
        "V2147483648__overflow.sql",
        "V1__你好.sql",
    ] {
        assert_eq!(version(name), None, "{name}");
    }
}

#[test]
fn releases_and_dev_are_contiguous_but_baselines_may_skip_releases() -> io::Result<()> {
    let first = (1, "V1__launcher.sql".into());
    let a = (2, "V2__a.sql".into());
    let b = (3, "V3__b.sql".into());
    let releases = [a.clone(), b.clone()];
    // 同一个已发布版本可有建库基线，但不能产生第二个同名历史身份。
    assert_eq!(validate_tail(RELEASES, FIRST_BASELINE, &releases)?, 3);
    // 从 V3 开始会丢掉 V2；重复 V2 也不能伪装成已连续发布两步。
    assert!(validate_tail(RELEASES, FIRST_BASELINE, std::slice::from_ref(&b)).is_err());
    assert!(validate_tail(RELEASES, FIRST_BASELINE, &[a.clone(), a]).is_err());
    assert!(validate_tail(DEV, 3, std::slice::from_ref(&b)).is_err());
    validate_baselines(&[first.clone(), (3, "V3__anchor.sql".into())], &releases)?;
    assert!(validate_baselines(&[first.clone(), b], &releases).is_err());
    assert!(validate_baselines(&[first.clone(), (4, "V4__anchor.sql".into())], &releases).is_err());
    assert!(validate_baselines(&[first, (1, "V1__duplicate.sql".into())], &releases).is_err());
    assert!(validate_baselines(&[], &releases).is_err());
    assert!(validate_baselines(&[(1, "V1__other.sql".into())], &releases).is_err());
    Ok(())
}

#[test]
fn first_release_embeds_v1_once_in_every_mode() -> io::Result<()> {
    let work = tempdir()?;
    let root = work.path();
    seed_initial_catalogs(root)?;
    let generated = root.join("database_migrations.rs");

    for (mode, debug) in [(Mode::Production, false), (Mode::Debug, true), (Mode::Tagged, false)] {
        emit(root, root, mode)?;
        let output = fs::read_to_string(&generated)?;
        assert!(output.contains("const RELEASE_VERSION: usize = 1;"));
        assert_eq!(output.matches("\"V1__launcher.sql\"").count(), 1);
        assert!(output.contains(&format!("/{BASELINES}/V1__launcher.sql")));
        assert!(!output.contains("const LEGACY"));
        assert_eq!(output.contains("const DEVELOPMENT_VERSION: usize = 1;"), debug);
    }
    Ok(())
}

#[test]
fn only_untagged_debug_embeds_development_migrations() -> io::Result<()> {
    let work = tempdir()?;
    let root = work.path();
    seed_initial_catalogs(root)?;
    fixture_sql(&root.join(RELEASES).join("V2__release.sql"), "SELECT 2;\n")?;
    let dev = root.join(DEV).join("V3__development.sql");
    fixture_sql(&dev, "SELECT 3;\n")?;

    let generated = root.join("database_migrations.rs");
    emit(root, root, Mode::from_build(true, false))?;
    let debug = fs::read_to_string(&generated)?;
    assert!(debug.contains("V3__development.sql"));
    // 只编入开发脚本还不够，运行时也需要知道开发目录的尾部版本。
    assert!(debug.contains("#[cfg(ssmt4_database_dev)]\nconst DEVELOPMENT_VERSION: usize = 3;"));

    // 重用构建输出目录，检查从调试切换到发布也不会留下开发条目。
    emit(root, root, Mode::from_build(false, false))?;
    let release = fs::read_to_string(&generated)?;
    assert!(release.contains("const RELEASE_VERSION: usize = 2;"));
    assert!(release.contains("V2__release.sql"));
    assert!(!release.contains("V3__development.sql"));
    assert!(!release.contains("const DEVELOPMENT"));

    // 标签应覆盖配置档，即使打标签的是调试构建也应拒绝散落的 SQL。
    for debug in [false, true] {
        let Err(error) = emit(root, root, Mode::from_build(debug, true)) else {
            panic!("带标签的构建接受了开发迁移");
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("合并为正式迁移"), "{error}");
    }
    // 非法条目不能被当成无迁移；清空后仍允许保留 Git 的目录标记。
    let stray = root.join(DEV).join("notes.txt");
    fs::remove_file(dev)?;
    fixture_sql(&stray, "非迁移条目\n")?;
    let Err(error) = emit(root, root, Mode::Tagged) else {
        panic!("带标签的构建接受了非法开发目录条目");
    };
    let error = error.to_string();
    assert!(error.contains("notes.txt") && error.contains("合并为正式迁移"), "{error}");
    // 构建通过后，发布标签不会改变已验证的生产迁移清单。
    fs::remove_file(stray)?;
    emit(root, root, Mode::Tagged)?;
    assert_eq!(fs::read_to_string(generated)?, release);
    Ok(())
}

fn seed_initial_catalogs(root: &Path) -> io::Result<()> {
    // 保留标记覆盖来自 Git 的空目录，基线文件本身仍不可缺。
    for dir in [BASELINES, RELEASES, DEV] {
        let path = root.join(dir);
        at_path(&path, fs::create_dir_all(&path))?;
        fixture_sql(&path.join(".keep"), "")?;
    }
    fixture_sql(&root.join(BASELINES).join("V1__launcher.sql"), "SELECT 1;\n")
}

fn fixture_sql(path: &Path, contents: &str) -> io::Result<()> {
    // 构建夹具失败时应指出文件路径，不能误报为生成清单失败。
    let result = fs::write(path, contents);
    at_path(path, result)
}
