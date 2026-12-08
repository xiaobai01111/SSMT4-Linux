//! 注入真实的 Linux 文件和管道故障，验证后备输出以及业务进程的退出语义。

use super::*;

#[test]
fn unregistered_layout_keeps_diagnostics_off_disk() -> TestResult {
    let dir = tempfile::tempdir()?;
    let data = dir.path().join(".SSMT4-Linux");
    let logs = data.join("logs");
    // 日志目录可写，但已有业务目录且缺少登记，不能推断用户允许写盘。
    fs::create_dir_all(data.join("resource"))?;
    fs::create_dir(&logs)?;
    let output = complete(&mut command(dir.path()), &[entry("ERROR", "visible")])?;
    assert!(output.status.success(), "{output:?}");
    let text = std::str::from_utf8(&output.stderr)?;
    assert!(text.contains("日志存储策略无法读取，已暂停写盘"), "{text}");
    assert!(text.lines().any(|line| line.ends_with(r"ERROR [frontend] visible：底层读取失败 | a\nb")));
    assert!(fs::read_dir(logs)?.next().is_none());
    assert!(!dir.path().join("elsewhere").exists());
    Ok(())
}

#[test]
fn existing_non_directory_causes_terminal_fallback_without_overwrite() -> TestResult {
    let dir = tempfile::tempdir()?;
    let data = dir.path().join(".SSMT4-Linux");
    let setup = Command::new(APP)
        .env("HOME", dir.path())
        .env_remove(ssmt4_linux::RESOURCE_ENV)
        .current_dir(dir.path())
        .arg("storage-bootstrap")
        .output()?;
    assert!(setup.status.success(), "{setup:?}");
    let path = data.join("logs");
    // 用现存普通文件阻止 mkdir，管理员和普通用户都会稳定命中此故障。
    let written = fs::write(&path, b"keep");
    written?;
    let output = complete(&mut command(dir.path()), &[entry("ERROR", "visible"), entry("DEBUG", "hidden")])?;
    assert!(output.status.success());
    let text = std::str::from_utf8(&output.stderr)?;
    assert!(text.lines().any(|line| line.contains("ERROR [core.diagnostics] 无法创建会话日志，其他输出不受影响：")));
    assert!(text.lines().any(|line| line.ends_with(r"ERROR [frontend] visible：底层读取失败 | a\nb")));
    assert!(!text.contains("hidden"));
    // 创建失败后必须保留占位文件，也不能把日志转存到 XDG。
    let retained = fs::read(path)?;
    assert_eq!(retained, b"keep");
    assert!(!dir.path().join("elsewhere").exists());
    Ok(())
}

#[test]
fn short_write_rolls_back_partial_record_and_reports_once() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut app = Command::new("sh");
    // 只限制一次性子进程；内核在文件上限处先短写，再以 EFBIG 拒绝后续字节。
    app.args(["-c", "trap '' XFSZ && ulimit -f 2 && exec \"$@\"", "logging-test", APP, "log-writer"])
        .env("HOME", dir.path())
        .env_remove("SSMT4_DESKTOP_PORT");
    // 即使 shell 使用 KiB 而不是 POSIX 的 512 字节块，两条小记录仍远小于上限，大记录则必定短写。
    let mut large = entry("ERROR", "large");
    large["message"] = json!("x".repeat(4095));
    // 第一次屏障提交首行，第二次在重试短记录前强制观测失败的批次。
    let flush = || json!({"v":2,"action":"flush","args":{}});
    let output = complete(&mut app, &[entry("ERROR", "first"), flush(), large, flush(), entry("ERROR", "last")])?;
    assert!(output.status.success(), "{output:?}");
    assert_short_write(std::str::from_utf8(&output.stderr)?, dir.path())
}

// 对照后备终端的完整记录与发生短写的磁盘记录。
fn assert_short_write(text: &str, home: &Path) -> TestResult {
    let notice = "ERROR [core.diagnostics] 会话日志写入失败，其他输出不受影响：";
    let large = "ERROR [frontend] x";
    assert_eq!(text.lines().filter(|line| line.contains(notice)).count(), 1, "{text}");
    assert!(text.lines().any(|line| line.contains(large)), "{text}");
    assert!(text.lines().any(|line| line.ends_with(r"ERROR [frontend] first：底层读取失败 | a\nb")));
    assert!(text.lines().any(|line| line.ends_with(r"ERROR [frontend] last：底层读取失败 | a\nb")));
    // 磁盘不能保留半条大记录，但回滚后的空位仍应容纳后续小记录。
    let saved = fs::read_to_string(session_path(home)?)?;
    let expected = text.split_inclusive('\n').filter(|line| !line.contains(notice) && !line.contains(large));
    assert!(saved.split_inclusive('\n').eq(expected), "磁盘：{saved}\n终端：{text}");
    Ok(())
}

#[test]
fn rejects_invalid_args_and_forged_renderer_records() -> TestResult {
    let dir = tempfile::tempdir()?;
    // 旧模式开关已移除，启动失败仍写入同一文本协议。
    let invalid = command(dir.path()).arg("--Nuxt-logs-NOT_A_LEVEL").output()?;
    assert!(!invalid.status.success());
    let diagnostics = saved_session(dir.path(), &invalid)?;
    assert!(diagnostics.contains("日志等级由开发或生产启动方式决定"));
    // 伪造来源以及未定义的等级 都要拒绝，之后的有效帧仍应得到回执。
    let valid_home = tempfile::tempdir()?;
    let mut forged = entry("ERROR", "forged");
    forged["source"] = json!("[Rust-console]");
    let output = complete(&mut command(valid_home.path()), &[forged, entry("ALL", "bad_level"), entry("ERROR", "ok")])?;
    assert!(output.status.success());
    let replies = std::str::from_utf8(&output.stdout)?;
    assert_eq!(replies.lines().skip(1).collect::<Vec<_>>(), ["invalid event", "invalid event", "ok"]);
    let logs = saved_session(valid_home.path(), &output)?;
    assert_eq!(logs.lines().filter(|line| line.contains("ERROR [frontend]")).count(), 1);
    assert!(logs.contains("ERROR [frontend] ok"));
    Ok(())
}

#[test]
fn broken_terminal_reports_to_the_file_and_keeps_writing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let full = fs::File::options().write(true).open("/dev/full")?;
    let mut child = command(dir.path()).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(full).spawn()?;
    // 向真实的失败输出设备写入，不改变测试进程自身的 stderr。
    let mut input = child.stdin.take().unwrap();
    // 终端从第一条就失败，之后仍须继续接收，故障本身只记一次。
    for name in ["first", "second"] {
        writeln!(input, "{}", entry("ERROR", name))?;
    }
    drop(input);
    assert!(child.wait()?.success());
    // 独立进程关闭后，正式文件仍可逐行解析。
    let records = fs::read_to_string(session_path(dir.path())?)?;
    assert_eq!(records.matches("终端日志不可写，其他输出不受影响").count(), 1);
    assert!(records.contains("ERROR [frontend] first"));
    assert!(records.contains("ERROR [frontend] second"));
    Ok(())
}
