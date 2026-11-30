//! 通过临时程序和运行库助手验证查找顺序、执行权限、退出状态和超时回收。

use super::super::write_fixture;
use super::*;
use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};

/// 受控脚本只比较字面参数。测试中的分号和命令替换必须按普通文字传递。
#[test]
fn checks_presence_permissions_literal_arguments_and_exit_status() -> io::Result<()> {
    // 在独立进程写入并执行临时脚本。并行测试 fork 时短暂继承的写句柄会让 Linux 拒绝 exec。
    const CHILD: &str = "SSMT4_TEST_EXECUTABLE_FIXTURE";
    if env::var_os(CHILD).is_none() {
        let output = Command::new(env::current_exe()?)
            .args(["--exact", "server::system::dependencies::tests::checks_presence_permissions_literal_arguments_and_exit_status"])
            .env(CHILD, "1")
            .output()?;
        let report = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && report.contains("1 passed"), "{report}");
        return Ok(());
    }
    // 带空格的绝对文件名也应作为单个路径传给 exec。
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("with space");
    let probe = |args| program_check(&file, args, Duration::from_secs(2));
    assert!(matches!(probe(None), Detection::Unavailable(_)));
    write_fixture(&file, "#!/bin/sh\n[ \"$1\" = 'a;$(false)' ]\n")?;
    // 先验证没有执行权的常规文件不会被误判为可用。
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    assert!(matches!(probe(None), Detection::Unavailable(_)));
    fs::set_permissions(&file, fs::Permissions::from_mode(0o700))?;
    assert_eq!(probe(None), Detection::Detected(()));
    assert_eq!(probe(Some(&["a;$(false)"])), Detection::Detected(()));
    assert!(matches!(probe(Some(&[])), Detection::Unavailable(_)));
    // 一个存在且可执行的文件仍可能因为解释器缺失而不能运行。
    write_fixture(&file, "#!/missing/ssmt4-interpreter\n")?;
    assert!(matches!(probe(Some(&[])), Detection::Error(_)));
    Ok(())
}

/// PATH 候选按顺序检查；无 PATH 时只能判断绝对路径。
#[test]
fn searches_past_non_executable_matches_and_rejects_plain_text() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    for dir in [&first, &second] {
        fs::create_dir(dir)?;
        write_fixture(&dir.join("probe"), "exit 0\n")?;
    }
    let runnable = second.join("probe");
    fs::set_permissions(&runnable, fs::Permissions::from_mode(0o700))?;
    // 非目录 PATH 条目与不可执行的同名文件都不应遮住后续可用项。
    let search = env::join_paths([&first.join("probe"), &first, &second]).map_err(io::Error::other)?;
    assert_eq!(resolve(Path::new("probe"), Some(&search))?, runnable);
    // 后续目录缺少该程序时，先前候选的权限错误仍应返回给调用方。
    let denied = env::join_paths([first.as_path(), temp.path()]).map_err(io::Error::other)?;
    assert_eq!(resolve(Path::new("probe"), Some(&denied)).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(resolve(Path::new("probe"), None).expect_err("无 PATH").kind(), io::ErrorKind::Unsupported);
    // 可执行位并不保证文件格式可执行，尤其不能把普通文本自动交给 shell。
    assert!(matches!(program_check(&runnable, Some(&[]), Duration::from_secs(2)), Detection::Error(_)));
    Ok(())
}

#[test]
fn getent_lookup_keeps_the_first_regular_file_even_without_execute_permission() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let absent = temp.path().join("absent");
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    assert_eq!(first_regular_file([absent.as_path(), temp.path()]).unwrap_err().kind(), io::ErrorKind::NotFound);
    for file in [&first, &second] {
        write_fixture(file, "")?;
    }
    // getent 的真实调用不会为权限不足的首选路径再次查找后备文件。
    fs::set_permissions(&first, fs::Permissions::from_mode(0o600))?;
    fs::set_permissions(&second, fs::Permissions::from_mode(0o700))?;
    let selected = first_regular_file([absent.as_path(), first.as_path(), second.as_path()])?;
    assert_eq!(selected, first);
    assert_eq!(executable(selected).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    Ok(())
}

/// 在超时后检查直接子进程的 /proc 目录，确保已经等待并回收。
#[test]
fn timeout_terminates_and_reaps_the_command() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let pidfile = dir.path().join("pid");
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg("echo $$ > \"$1\"; exec sleep 20").arg("probe").arg(&pidfile);
    let error = run_command(&mut command, Stdio::null(), Duration::from_millis(300)).expect_err("应超时");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    let pid = fs::read_to_string(pidfile)?;
    assert!(!Path::new("/proc").join(pid.trim()).try_exists()?);
    Ok(())
}

/// 用受控助手模拟库构造函数提前退出和阻塞。两种结果都不能报告装载成功。
#[test]
fn requires_completed_library_check_and_limits_its_runtime() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let helper = temp.path().join("helper");
    write_fixture(&helper, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
    let lib = Path::new("candidate.so");
    assert!(matches!(library_check(lib, &helper, Duration::from_secs(2)), Detection::Error(_)));
    // 与普通程序共用超时回收路径，库构造或卸载阻塞时不能拖住应用。
    write_fixture(&helper, "#!/bin/sh\nexec sleep 20\n")?;
    assert!(matches!(library_check(lib, &helper, Duration::from_millis(100)), Detection::Error(e) if e.contains("超时")));
    Ok(())
}

/// 核对助手的约定退出码，并确认装载失败和信号终止时保留了原始进程状态。
#[test]
fn distinguishes_library_exit_codes_from_signals() {
    let library = Path::new("candidate.so");
    for (code, expected) in [
        (LOADED, Detection::Detected(())),
        (MISSING, Detection::Unavailable("动态链接器找不到 candidate.so".into())),
        (DENIED, Detection::Unavailable("无权装载 candidate.so".into())),
    ] {
        // Linux wait 状态用高字节保存正常退出码，因信号退出时信号编号在低位。
        let status = ExitStatus::from_raw(i32::from(code) << 8);
        assert_eq!(library_outcome(library, status), expected);
    }
    for status in [ExitStatus::from_raw(i32::from(LOAD_FAILED) << 8), ExitStatus::from_raw(Signal::TERM.as_raw())] {
        assert_eq!(library_outcome(library, status), Detection::Error(format!("无法装载 candidate.so，探测进程 {status}")));
    }
}

/// 动态链接器能区分目标缺失、依赖缺失和错误的 ELF 格式。
#[test]
fn identifies_missing_and_broken_libraries() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let lib = dir.path().join("sample.so");
    assert_eq!(probe_library(&lib), MISSING);
    // 即使路径绝对且包含目录，也要把库自身缺失与依赖缺失区分开。
    // 文件已存在，错误数据应表现为装载失败而不是缺失。
    write_fixture(&lib, "not an ELF library")?;
    assert_eq!(probe_library(&lib), LOAD_FAILED);
    assert_eq!(library_failure(&lib, "other.so: cannot open shared object file: No such file or directory"), LOAD_FAILED);
    assert!(matches!(check(&[Dependency::Library(Path::new(""))], Duration::ZERO).as_slice(), [Detection::Error(_)]));
    Ok(())
}
