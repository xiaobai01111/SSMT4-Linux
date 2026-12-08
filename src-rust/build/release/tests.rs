//! 在隔离目录中验证软件版本、标签和更新说明，不依赖资源检出。

use super::*;
use tempfile::tempdir;

const VERSION: &str = "1.10.0-rc.2+linux.9";
const TAG: &str = "v1.10.0-rc.2+linux.9";
const CONFIG: &str = "resource/SSMT4-Linux/sources.toml";
// 有意颠倒 JSON 键序、留空一组，并保留一项内部的换行和 Markdown。
const NOTES_JSON: &str =
    r#"{"removed":[],"fixed":["修复路径"],"version":"1.10.0-rc.2+linux.9","added":["支持 `离线` 查看","第一行\n第二行"]}"#;
const MARKDOWN: &str = "## 新增\n\n- 支持 `离线` 查看\n- 第一行\n  第二行\n\n## 修复\n\n- 修复路径\n";

#[test]
fn rejects_malformed_or_non_string_versions() -> io::Result<()> {
    let root = tempdir()?;
    let path = root.path().join(VERSION_FILE);
    // 资源清单不参与校验；版本必须是项目文件里的严格 SemVer 字符串。
    for value in ["1", r#""1.2""#, r#""v1.2.3""#, r#""01.2.3""#, r#""1.2.3 ""#, r#""1.2.3-01""#] {
        write_file(&path, &format!(r#"{{"version":{value},"added":["新增条目"],"fixed":[],"removed":[]}}"#))?;
        assert!(read_release(root.path(), None, None).is_err(), "{value}");
    }
    Ok(())
}

#[test]
fn invalid_project_metadata_never_falls_back_to_resource() -> io::Result<()> {
    let root = tempdir()?;
    let config = root.path().join(CONFIG);
    fs::create_dir_all(config.parent().unwrap())?;
    write_file(&config, "version = \"1.0.0\"\n[Release.Notes]\nbody = \"旧说明\"\n")?;
    let out = tempdir()?;
    let emit = || read_release(root.path(), None, None).and_then(|release| release.emit(out.path()));
    // 缺文件与内容无效必须可区分，不能用可读的旧配置把两种错误掩盖。
    let missing = emit().unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    assert!(missing.to_string().contains(VERSION_FILE));
    // 即使资源里有版本和旧说明，项目文件缺字段、类型不符或没有实质条目都不能发布。
    for input in [
        "{",
        r#"{"added":["修复路径"],"fixed":[],"removed":[]}"#,
        r#"{"version":"1.0.0","added":["修复路径"],"fixed":[]}"#,
        r#"{"version":"1.0.0","added":"新功能","fixed":[],"removed":[]}"#,
        r#"{"version":"1.0.0","added":[],"fixed":[],"removed":[]}"#,
        r#"{"version":"1.0.0","added":[" \t"],"fixed":["其他修复"],"removed":[]}"#,
    ] {
        write_file(&root.path().join(VERSION_FILE), input)?;
        let error = emit().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{input}");
        assert!(error.to_string().contains(VERSION_FILE));
    }
    // 上述校验均发生在写出正文之前，不能留下可被误发布的文件。
    assert!(!out.path().join("release-notes.md").try_exists()?);
    Ok(())
}

#[test]
fn cargo_release_and_both_packagers_ignore_the_resource_version() -> io::Result<()> {
    let root = tempdir()?;
    let out = tempdir()?;
    write_file(&root.path().join(VERSION_FILE), NOTES_JSON)?;
    // 不检出资源即可编译本机发行二进制；打包时也不接受配置版本覆盖软件版本。
    assert_eq!(read_release(root.path(), None, None)?.version.to_string(), VERSION);
    let config = root.path().join(CONFIG);
    fs::create_dir_all(config.parent().unwrap())?;
    write_file(&config, "version = \"99.0.0\"\n")?;
    let tag = Some(OsStr::new(TAG));
    for (release_tag, local_tag) in [(tag, None), (None, tag)] {
        let release = read_release(root.path(), release_tag, local_tag)?;
        assert_eq!(release.version.to_string(), VERSION);
        release.emit(out.path())?;
        assert_eq!(fs::read_to_string(out.path().join("release-notes.md"))?, MARKDOWN);
    }
    Ok(())
}

#[test]
fn optional_tags_must_match_the_complete_project_version() -> io::Result<()> {
    let root = tempdir()?;
    write_file(&root.path().join(VERSION_FILE), NOTES_JSON)?;
    // SemVer 比较优先级时忽略构建元数据，而两种发布标签都必须逐字一致。
    for tag in ["", VERSION, "V1.10.0-rc.2+linux.9", "v1.10.0-rc.2", "v1.10.0-rc.2+linux.8"] {
        let tag = Some(OsStr::new(tag));
        assert!(read_release(root.path(), tag, None).is_err(), "{tag:?}");
        assert!(read_release(root.path(), None, tag).is_err(), "{tag:?}");
    }
    // 不能让两个打包模式同时接管发布，即使传入的是同一个正确标签。
    let tag = Some(OsStr::new(TAG));
    assert!(read_release(root.path(), tag, tag).is_err());
    Ok(())
}
