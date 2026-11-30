//! 用真正的子进程和目录 FD 验证诊断边界，
//! 测试不需要安装 Proton 或执行外部安装介质。

use super::*;
use std::{
    fs,
    io::Read,
    os::unix::fs::{PermissionsExt, symlink},
    sync::mpsc,
    thread,
    time::Duration,
};

// 脚本是编译进测试目标的固定输入，不是运行时协议的一部分。
fn shell(script: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script]);
    cmd
}

#[test]
fn private_default_discards_both_streams_without_blocking_installation() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    // 密钥可跨两条标准流；不依赖匹配正文来决定是否能持久化。
    let mut cmd = shell(
        "test /proc/self/fd/1 -ef /dev/null && test /proc/self/fd/2 -ef /dev/null || exit 97; printf '%s\\n' '-----BEGIN PRIVATE KEY-----'; printf 'installer-secret\\n' >&2; head -c 5000000 /dev/zero >&2; : > installed; exit 23",
    );
    cmd.current_dir(tmp.path());
    let status = capture::run(cmd, None::<fn() -> io::Result<File>>, &mut None)?;
    assert_eq!(status.code(), Some(23));
    assert!(tmp.path().join("installed").is_file());
    assert!(!tmp.path().join(GROUP).try_exists()?);
    Ok(())
}

#[test]
fn silent_process_creates_no_directory() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = File::open(tmp.path())?;
    let status = capture::run(shell("exit 7"), Some(|| create_log(&root, 14)), &mut None)?;
    assert_eq!(status.code(), Some(7));
    // 即便向导非零退出，也不能创建空正文冒充容器诊断。
    assert!(!tmp.path().join(GROUP).try_exists()?);
    Ok(())
}

#[test]
fn combined_output_is_private_and_capped_without_affecting_exit() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = File::open(tmp.path())?;
    let cmd = shell("printf OUT; printf ERR >&2; head -c 9000000 /dev/zero; exit 23");
    assert_eq!(capture::run(cmd, Some(|| create_log(&root, 12)), &mut None)?.code(), Some(23));
    let dir = tmp.path().join("Game/12");
    assert_eq!(fs::metadata(&dir)?.mode() & 0o077, 0);
    let mut file = File::open(dir.join(OUTPUT))?;
    assert_eq!(file.metadata()?.len(), LIMIT as u64);
    assert_eq!(file.metadata()?.mode() & 0o077, 0);
    // 文件既不能是 stdout 的副本，也不能把字节当作可解码的文本按行截取。
    let mut header = [0; 8];
    file.read_exact(&mut header)?;
    assert_eq!(&header, b"OUTERR\0\0");
    assert!(has_output(&root, 12)?);
    // 邻近任务的日志不能让另一个游戏显示为可用。
    assert_eq!(has_output(&root, 13).unwrap_err().kind(), io::ErrorKind::NotFound);
    Ok(())
}

#[test]
fn log_files_are_not_reopened_and_links_are_not_followed() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = File::open(tmp.path())?;
    let sentinel = tempfile::NamedTempFile::new_in(tmp.path())?;
    let game = tmp.path().join("Game/3");
    let file = game.join(OUTPUT);
    task(&root, 3, true)?;
    // 两种链接均不得用作日志文件，也不能借本次输出覆盖哨兵。
    for symbolic in [true, false] {
        if symbolic {
            symlink(sentinel.path(), &file)?;
        } else {
            fs::hard_link(sentinel.path(), &file)?;
        }
        assert!(has_output(&root, 3).is_err());
        assert!(create_log(&root, 3).is_err());
        assert_eq!(sentinel.as_file().metadata()?.len(), 0);
        fs::remove_file(&file)?;
    }
    // 已有的同名文件即使是本用户所有，也不能被一次确认“顺便”覆盖。
    let mut existing = File::create_new(&file)?;
    std::io::Write::write_all(&mut existing, b"before")?;
    existing.set_permissions(fs::Permissions::from_mode(0o644))?;
    assert!(has_output(&root, 3).is_err());
    assert!(create_log(&root, 3).is_err());
    let preserved = fs::read(&file)?;
    assert_eq!(preserved, b"before");
    // 上级任务号若被改成链接，也不允许借它访问其他目录。
    symlink(game, tmp.path().join("Game/4"))?;
    assert!(task(&root, 4, true).is_err());
    Ok(())
}

#[test]
fn inherited_writer_cannot_hold_exit_receipt() -> io::Result<()> {
    let (input, release) = io::pipe()?;
    let mut cmd = shell("exec 3<&0; cat <&3 >/dev/null & printf done; exit 19");
    cmd.stdin(input);
    let (tx, rx) = mpsc::channel();
    // 后代还持有 stderr，但须等测试端关闭 release 才退出，故能确定没有依赖管道 EOF。
    thread::scope(|scope| {
        let reporter = scope.spawn(move || {
            let status = capture::run(cmd, Some(tempfile::tempfile), &mut None);
            let delivered = tx.send(status);
            delivered.expect("回执通道提前断开");
        });
        let result = rx.recv_timeout(Duration::from_secs(5));
        drop(release);
        reporter.join().expect("回执线程异常退出");
        let status = result.expect("等待继承写端导致向导退出回执卡住")?;
        assert_eq!(status.code(), Some(19));
        Ok(())
    })
}

#[test]
fn denied_sink_still_drains_noisy_child() -> io::Result<()> {
    // 写入失败不能向安装器注入 SIGPIPE，也不能用诊断故障替换真实退出码。
    let cmd = shell("head -c 9000000 /dev/zero || exit 99; exit 11");
    let mut warning = None;
    let status = capture::run(cmd, Some(|| Err(denied())), &mut warning)?;
    assert!(warning.unwrap().contains("PermissionDenied"));
    assert_eq!(status.code(), Some(11));
    Ok(())
}
