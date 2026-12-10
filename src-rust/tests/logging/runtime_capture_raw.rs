//! 走实际 Rust 助手和 systemd 游戏会话，原始文件不依赖统一采集记录。

use super::*;
use std::os::unix::fs::symlink;

const GAME: &str = "raw-app";
const CAPACITY: usize = 4 * 1024 * 1024;

fn fixture_database(home: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
    // 这里只需登记本机测试程序；不要求开发者工作树里的游戏资源已经通过分发校验。
    let output = app(home).current_dir(home).arg("storage-bootstrap").output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let layout: Value = serde_json::from_slice(&output.stdout)?;
    let db = Connection::open(active_path(&layout, "config")?.join("ssmt4.sqlite3"))?;
    Ok(db)
}

fn run(home: &Path, raw: Option<&str>) -> Result<Value, Box<dyn std::error::Error>> {
    let mut command = app(home);
    if let Some(value) = raw {
        command.env("SSMT4_RAW_GAME_LOG", value);
    }
    let output = command.args(["ui-game-profile", "launch", GAME]).output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let logs = String::from_utf8_lossy(&output.stderr);
    assert!(logs.contains("INFO [application.stderr] raw-stderr"), "{logs}");
    assert!(logs.contains("INFO [application.stderr] fixture-bare-raw-value"), "{logs}");
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn verify_files(directory: &Path) -> TestResult {
    let mut names = fs::read_dir(directory)?.map(|entry| entry.map(|value| value.file_name())).collect::<io::Result<Vec<_>>>()?;
    names.sort();
    let [stderr, stdout] = names.as_slice() else { return Err(io::Error::other("应为同次启动保留两条原始输出").into()) };
    // 文件名前缀必须是同一游戏的同一个会话，而不是每个输出流各自分配编号。
    let stem = stdout.to_str().and_then(|name| name.strip_suffix(".stdout.log")).unwrap_or_default();
    assert!(stem.starts_with("raw-app-"));
    assert_eq!(stderr.to_str(), Some(format!("{stem}.stderr.log").as_str()));
    let errors = fs::read(directory.join(stderr))?;
    assert_eq!(errors, b"raw-stderr\nfixture-bare-raw-value\n");
    let bytes = fs::read(directory.join(stdout))?;
    assert_eq!(bytes.len(), CAPACITY);
    assert!(bytes.iter().all(|&byte| byte == 0));
    assert_eq!(fs::metadata(directory.join(stdout))?.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn raw_game_capture_is_opt_in_bounded_and_does_not_follow_redirected_storage() -> TestResult {
    if !supports_user_sessions() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let db = fixture_database(home)?;
    let exe = home.join("raw-game");
    // 宿主开关不能进入游戏。可见文本和二进制输出分别验证两条管道及容量边界。
    executable(
        &exe,
        "#!/bin/sh\n[ -z \"${SSMT4_RAW_GAME_LOG+x}\" ] || exit 41\nhead -c 4194305 /dev/zero\nprintf 'raw-stderr\\nfixture-bare-raw-value\\n' >&2\n",
    )?;
    save_launch((home, &db), GAME, &json!({"runtime":{"mode":"native"},"launch":{"executable":exe,"cwd":home}}))?;
    let raw = home.join(".SSMT4-Linux/logs/game-raw");
    // 未设置和显式的非开启值都不能在用户日志目录留下文件夹。
    for value in [None, Some("0")] {
        assert_eq!(run(home, value)?["completed"], true);
        assert!(!raw.try_exists()?);
    }
    let receipt = run(home, Some("1"))?;
    assert_eq!(receipt["captureWarnings"], json!([{"kind":"collectorDropped","count":1},{"kind":"rawOutputTruncated"}]));
    verify_files(&raw)?;

    let outside = home.join("outside");
    fs::create_dir(&outside)?;
    // 把成功样本移开，让下一次启动面对被重定向的目录入口。
    let redirected = fs::rename(&raw, home.join("first-capture")).and_then(|()| symlink(&outside, &raw));
    redirected?;
    // 文件系统拒收只增加采集告警，游戏仍以实际的成功状态返回。
    let receipt = run(home, Some("1"))?;
    assert_eq!(receipt["captureWarnings"], json!([{"kind":"collectorDropped","count":1},{"kind":"rawOutputIncomplete"}]));
    assert_eq!(fs::read_dir(outside)?.count(), 0);
    Ok(())
}
