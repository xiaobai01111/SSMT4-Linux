//! 用真正的隔离 Git 仓库覆盖提交固定、受控读取和进程退出。

use super::*;
use std::{os::unix::fs::symlink, process::Stdio};
use tempfile::TempDir;

// Proton 模板应直接位于模拟仓库根下的同名目录。
const PROTON: &str = "Proton/sources.toml";

fn git(repo: &Path, args: &[&str]) -> io::Result<()> {
    // 临时仓库使用自己的身份与模板设置，避免受开发者全局配置影响。
    let status = Command::new(git_program()?)
        .current_dir(repo)
        .env_clear()
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args(["-c", "user.name=Resource Test", "-c", "user.email=resource@test.invalid"])
        .args(args)
        .stdout(Stdio::null())
        .status()?;
    assert!(status.success(), "Git 夹具命令失败 {args:?}: {status}");
    Ok(())
}

// 报出测试文件路径可以区分夹具写入错误和 Git 来源错误。
fn write_fixture(path: PathBuf, content: impl AsRef<[u8]>) -> io::Result<()> {
    let result = fs::write(&path, content);
    result.map_err(|error| io::Error::new(error.kind(), format!("写入测试清单 {}: {error}", path.display())))
}

// 将当前工作树明确写入新提交，以区分未提交修改和分支移动。
fn record_snapshot(repo: &Path) -> io::Result<()> {
    git(repo, &["add", "--all"])?;
    git(repo, &["commit", "-qm", "资源快照"])
}

fn repository() -> io::Result<TempDir> {
    let temp = tempfile::tempdir()?;
    git(temp.path(), &["init", "-q", "--template=", "-b", "snapshot"])?;
    // 模拟仓库扁平放置来源清单，只包含对象读取需要的合成数据。
    super::super::tests::seed_bundle(temp.path())?;
    record_snapshot(temp.path())?;
    Ok(temp)
}

#[test]
fn pinned_commit_ignores_worktree_and_branch_changes() -> io::Result<()> {
    let temp = repository()?;
    let repo = temp.path();
    // 固定的是可移动分支的提交，而不是一个预先固定不变的输入 ID。
    let source = GitSource::pin(repo, "refs/heads/snapshot")?;
    let original = fs::read(repo.join(INDEX))?;
    assert_eq!(source.read_full_file(INDEX)?, original);
    let original_proton = fs::read(repo.join(PROTON))?;
    assert_eq!(source.read_full_file(PROTON)?, original_proton);

    // 改动进入工作区或分支后都不会改变现有来源。新来源则读到新提交。
    let changed = b"version = 2\nfiles = []\n";
    write_fixture(repo.join(INDEX), changed)?;
    assert_eq!(source.read_full_file(INDEX)?, original);
    record_snapshot(repo)?;
    assert_eq!(source.read_full_file(INDEX)?, original);
    assert_eq!(GitSource::pin(repo, "HEAD")?.read_full_file(INDEX)?, changed);
    Ok(())
}

#[test]
fn refuses_ledger_program_and_untrusted_paths() -> io::Result<()> {
    let temp = repository()?;
    let repo = temp.path();
    let package = "resource/package.toml";
    let program = "SSMT4-Linux/sources.toml";
    // 即便错误地提交了这两个文件，两种资源读取都必须拒绝这些输入。
    fs::create_dir(repo.join("SSMT4-Linux"))?;
    write_fixture(repo.join(package), b"version = 1\n")?;
    write_fixture(repo.join(program), b"version = 1\n")?;
    record_snapshot(repo)?;

    // 检查白名单拒绝完整读取，也拒绝仅探测版本。
    let source = GitSource::pin(repo, "HEAD")?;
    for path in [package, program, "../Proton/sources.toml", "/Proton/sources.toml", "Proton//sources.toml"] {
        assert!(source.read_header_3_lines(path).is_err(), "{path}");
        assert!(source.read_full_file(path).is_err(), "{path}");
    }
    Ok(())
}

#[test]
fn accepts_literal_utf8_branch_and_annotated_tag() -> io::Result<()> {
    let temp = repository()?;
    let root = temp.path();
    // 字面引用支持 Git 合法的 UTF-8 字符，标签可解引用到其提交。
    git(root, &["branch", "发布"])?;
    git(root, &["tag", "-m", "资源快照", "资源版本"])?;
    let original = fs::read(root.join(INDEX))?;
    for name in ["refs/heads/发布", "refs/tags/资源版本"] {
        let source = GitSource::pin(root, name)?;
        let header = source.read_header_3_lines(INDEX)?;
        assert!(original.starts_with(&header));
        assert_eq!(source.read_full_file(INDEX)?, original);
    }
    Ok(())
}

#[test]
fn refuses_nonliteral_references_and_missing_commits() -> io::Result<()> {
    let temp = repository()?;
    // 已存在提交派生出的表达式也不得绕过字面引用检查。
    for reference in ["--help", "HEAD^{tree}", "HEAD~0", "HEAD@{0}", "@", "refs/heads/含 空格", "HEAD:resource", "../HEAD"] {
        assert!(matches!(
            GitSource::pin(temp.path(), reference),
            Err(error) if error.kind() == io::ErrorKind::InvalidInput
        ));
    }
    // 合法格式的不存在引用由 Git 报错，不能当成空结果。
    assert!(GitSource::pin(temp.path(), "refs/heads/missing").is_err());
    Ok(())
}

#[test]
fn refuses_symbolic_links_and_directories_in_commit() -> io::Result<()> {
    let temp = repository()?;
    let repo = temp.path();
    fs::create_dir(repo.join("Linked"))?;
    symlink("../Proton/sources.toml", repo.join("Linked/sources.toml"))?;
    // 文件名与目录名可以相同，发现树对象时也应该拒绝。
    fs::create_dir_all(repo.join("Directory/sources.toml"))?;
    write_fixture(repo.join("Directory/sources.toml/content"), b"version = 1\n")?;
    record_snapshot(repo)?;
    let source = GitSource::pin(repo, "HEAD")?;
    // Git 的链接记录同样是 blob，只检查类型会将链接内容误认为清单。
    assert!(source.read_header_3_lines("Linked/sources.toml").is_err());
    assert!(source.read_full_file("Directory/sources.toml").is_err());
    Ok(())
}

#[test]
fn header_only_returns_three_lines_even_with_oversize_body() -> io::Result<()> {
    let temp = repository()?;
    let repo = temp.path();
    let header = b"version = 4\n# second\n# third\n";
    let mut bytes = header.to_vec();
    // 仅比两个边界各多一个字节，验证上限而非笼统的大文件错误。
    bytes.resize(FULL_LIMIT + 1, b'x');
    write_fixture(repo.join(PROTON), bytes)?;
    write_fixture(repo.join("Dxvk/sources.toml"), vec![b'x'; HEADER_LIMIT + 1])?;
    record_snapshot(repo)?;
    let source = GitSource::pin(repo, "HEAD")?;

    // 长正文会堵塞管道，读取三个完整行后关闭管道即可结束进程。
    assert_eq!(source.read_header_3_lines(PROTON)?, header);
    assert!(source.read_full_file(PROTON).is_err());
    assert!(source.read_header_3_lines("Dxvk/sources.toml").is_err());
    Ok(())
}

#[test]
fn capture_times_out_when_child_produces_no_output() {
    // 休眠助手不写出数据，用短时限验证等待管道本身受限。
    let mut command = Command::new("/bin/sleep");
    command.arg("60");
    assert!(matches!(
        capture(&mut command, ReadMode::Whole(16), Duration::from_millis(40)),
        Err(error) if error.kind() == io::ErrorKind::TimedOut
    ));
}

#[test]
fn failed_child_reports_only_known_stderr_categories() {
    let mut command = Command::new("/bin/sh");
    // 错误字符串夹有调用方私有数据，测试只允许固定类别和退出状态进入回执。
    command.args(["-c", "printf 'permission denied: private_input' >&2; exit 41"]);
    let error = capture(&mut command, ReadMode::Whole(16), Duration::from_secs(1)).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("41") && message.contains("权限不足"));
    assert!(!message.contains("private_input"));
}
