//! 使用隔离的 Git 仓库验证构建元数据，不依赖项目的资源检出。

use super::*;
use std::path::PathBuf;
use tempfile::{TempDir, tempdir};

const VERSION: &str = "1.10.0-rc.2+linux.9";
const MARKDOWN: &str = "  # 发布\n\n- 修复\n  ";
// 缩进、空行与末尾空格都是正文；只允许解析 TOML 时去掉分隔符。
const SNAPSHOT: &str = r#"version = "1.10.0-rc.2+linux.9"
[Release.Notes]
body = """
  # 发布

- 修复
  """
"#;

#[test]
fn accepts_strict_semver_and_preserves_markdown() -> io::Result<()> {
    let manifest = parse_manifest(SNAPSHOT.as_bytes(), None)?;
    assert_eq!(manifest.version, VERSION);
    assert_eq!(manifest.release.notes.body, MARKDOWN);
    Ok(())
}

#[test]
fn rejects_malformed_or_non_string_versions() {
    // 版本无效时，说明仍有效，避免夹具因缺少说明而误通过。
    for value in ["1", r#""1.2""#, r#""v1.2.3""#, r#""01.2.3""#, r#""1.2.3 ""#, r#""1.2.3-01""#] {
        let input = format!("version = {value}\n[Release.Notes]\nbody = \"# 说明\"\n");
        assert!(parse_manifest(input.as_bytes(), None).is_err(), "{value}");
    }
}

#[test]
fn rejects_missing_empty_or_blank_notes() {
    // 版本有效时，缺失字段、空串和解析后全是空白的正文分别失败。
    for input in ["", "\n[Release.Notes]\nbody = \"\"", "\n[Release.Notes]\nbody = \" \\t\\n\""] {
        let input = format!("version = \"1.2.3\"\n{input}");
        assert!(parse_manifest(input.as_bytes(), None).is_err(), "{input:?}");
    }
}

#[test]
fn optional_tag_must_match_the_complete_version() -> io::Result<()> {
    parse_manifest(SNAPSHOT.as_bytes(), Some(OsStr::new("v1.10.0-rc.2+linux.9")))?;
    // SemVer 比较优先级时忽略构建元数据，而发布标签必须逐字一致。
    for tag in [VERSION, "", "V1.10.0-rc.2+linux.9", "v1.10.0-rc.2", "v1.10.0-rc.2+linux.8"] {
        assert!(parse_manifest(SNAPSHOT.as_bytes(), Some(OsStr::new(tag))).is_err(), "{tag:?}");
    }
    Ok(())
}

#[test]
fn pin_accepts_only_a_full_lowercase_sha() -> io::Result<()> {
    let sha = "abcdef0123456789abcdef0123456789abcdef01";
    assert_eq!(parse_pin(sha)?, sha);
    assert_eq!(parse_pin(&format!("{sha}\n"))?, sha);
    // 与检出工作流约定一致：不能接受空格、NUL 或额外的行。
    for pin in ["HEAD", &sha[..39], &sha.to_uppercase(), &format!("{sha}\n\n"), &format!(" {sha}"), &format!("{sha}\0")] {
        assert!(parse_pin(pin).is_err(), "{pin:?}");
    }
    Ok(())
}

// 使用与构建相同的 Git 隔离环境，并为测试提交提供独立身份。
fn fixture_git(repo: &Path, args: &[&str]) -> io::Result<String> {
    let output = git_command()
        .current_dir(repo)
        .args(["-c", "user.name=Release Test", "-c", "user.email=release@test.invalid"])
        .args(args)
        .output()?;
    assert!(output.status.success(), "Git 夹具命令失败 {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

// 显式移动分支并返回新提交，测试不会把暂存状态当成 Git 对象快照。
fn record_snapshot(repo: &Path) -> io::Result<String> {
    fixture_git(repo, &["add", "--all"])?;
    fixture_git(repo, &["commit", "-qm", "发布快照"])?;
    fixture_git(repo, &["rev-parse", "HEAD"])
}

// 保留 TempDir 所有权，让每个测试结束后清理自己的工作树和对象库。
fn checkout() -> io::Result<(TempDir, PathBuf)> {
    let root = tempdir()?;
    let repo = root.path().join("resource");
    fs::create_dir_all(repo.join("SSMT4-Linux"))?;
    // 固定 Git 对象格式和模板，避免继承开发环境或执行用户钩子。
    fixture_git(&repo, &["init", "-q", "--template=", "--object-format=sha1"])?;
    write_file(&repo.join(MANIFEST), SNAPSHOT)?;
    set_pin(root.path(), &record_snapshot(&repo)?)?;
    Ok((root, repo))
}

fn set_pin(root: &Path, revision: &str) -> io::Result<()> {
    // 始终写应用根目录里的 pin，不在模拟仓库里创建 Git 引用。
    write_file(&root.join(PIN), revision)
}

fn remove_manifest(path: &Path) -> io::Result<()> {
    let removed = fs::remove_file(path);
    removed.map_err(|error| io::Error::new(error.kind(), format!("无法移除测试清单 {}：{error}", path.display())))
}

#[test]
fn emits_notes_from_pin_despite_head_and_worktree_changes() -> io::Result<()> {
    let (temp, repo) = checkout()?;
    let root = temp.path();
    let pin = fs::read_to_string(root.join(PIN))?;
    write_file(&repo.join(MANIFEST), "version = \"2.0.0\"\n[Release.Notes]\nbody = \"# 后续发布\"\n")?;
    let next = record_snapshot(&repo)?;
    // 分支已前移；替换引用和未提交的删除都不能覆盖固定提交。
    fixture_git(&repo, &["replace", pin.trim_end(), "HEAD"])?;
    remove_manifest(&repo.join(MANIFEST))?;
    // 模拟 Cargo 的独立输出目录，不把生成的说明误当成资源工作树文件。
    let out = tempdir()?;
    emit(root, out.path(), Some(OsStr::new("v1.10.0-rc.2+linux.9")))?;
    assert_eq!(fs::read_to_string(out.path().join("release-notes.md"))?, MARKDOWN);
    // 同一个检出仍可切换 pin，不能把旧的快照版本固定在程序实现中。
    set_pin(root, &next)?;
    assert_eq!(read_release(root, None)?.version, "2.0.0");
    Ok(())
}

#[test]
fn rejects_missing_objects_and_non_commit_object_ids() -> io::Result<()> {
    let (temp, repo) = checkout()?;
    let root = temp.path();
    fixture_git(&repo, &["tag", "-am", "发布标签", "fixture"])?;
    // 标签能解引用为有效提交、blob 也存在，但它们不是提交对象 ID。
    let blob = fixture_git(&repo, &["rev-parse", &format!("HEAD:{MANIFEST}")])?;
    let tag = fixture_git(&repo, &["rev-parse", "refs/tags/fixture"])?;
    // 全零值格式正确，但该对象不存在。
    for pin in ["0".repeat(40), blob, tag] {
        set_pin(root, &pin)?;
        assert!(read_release(root, None).is_err(), "{pin:?}");
    }
    Ok(())
}

#[test]
fn never_uses_parent_git_or_uncommitted_manifest() -> io::Result<()> {
    let (temp, repo) = checkout()?;
    let root = temp.path();
    let manifest = repo.join(MANIFEST);
    remove_manifest(&manifest)?;
    set_pin(root, &record_snapshot(&repo)?)?;
    // 恢复工作树文件但不提交，pin 仍然指向不含清单的提交。
    write_file(&manifest, SNAPSHOT)?;
    assert!(read_release(root, None).is_err());
    // 父仓库含同一提交；如果 Git 向上查找，读取就会错误地成功。
    set_pin(root, &fixture_git(&repo, &["rev-parse", "HEAD^"])?)?;
    let moved = fs::rename(root.join(GIT_DIR), root.join(".git"));
    moved.map_err(|error| io::Error::new(error.kind(), format!("无法在 {} 模拟父仓库：{error}", root.display())))?;
    assert!(read_release(root, None).is_err());
    Ok(())
}
