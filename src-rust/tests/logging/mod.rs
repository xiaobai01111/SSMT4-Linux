//! 通过真实二进制的标准流、独立 HOME 与文件锁检验启动协议及故障恢复。

mod business;
mod child_output;
mod control;
mod desktop;
mod failures;
mod instances;
mod runtime_capture;
#[path = "../fixtures/runtime.rs"]
mod runtime_fixture;
mod shutdown;

use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
// Cargo 注入当前测试构建出的二进制，避免从 PATH 选中旧版本。
const APP: &str = env!("CARGO_BIN_EXE_ssmt4-linux");

// 通过独立用户目录验证真正的固定路径，同时给出无关的 XDG 路径。
fn command(home: &Path) -> Command {
    let mut app = Command::new(APP);
    app.arg("log-writer")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("elsewhere"))
        .env_remove("SSMT4_DESKTOP_PORT")
        .env_remove(ssmt4_linux::RESOURCE_ENV);
    app
}

// 空资源目录会进入受限窗口，不会启动下载服务或写入本次测试要检查的磁盘日志。
fn seed_worktree(project: &Path) -> io::Result<()> {
    let resources = project.join("resource");
    runtime_fixture::install(&resources)?;
    let index = resources.join("resource");
    fs::create_dir_all(&index)?;
    fs::write(index.join("sources.toml"), "version = '1.0.0'\nsources = []\n")
}

// PATH 只放 Node 和当前版本的 Electron 夹具，不依赖开发机安装的裸名命令。
fn use_versioned_electron(command: &mut Command, project: &Path, name: &str) -> TestResult {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let node = Command::new("node").args(["-e", "process.stdout.write(process.execPath)"]).output()?;
    assert!(node.status.success(), "{node:?}");
    let bin = project.join("bin");
    fs::create_dir(&bin)?;
    symlink(std::ffi::OsStr::from_bytes(&node.stdout), bin.join("node"))?;
    symlink(Path::new(env!("CARGO_MANIFEST_DIR")).join("src-rust/tests/logging/fixtures/electron"), bin.join(name))?;
    command.env("PATH", bin).env_remove("SSMT4_ELECTRON").env_remove("SSMT4_INSTALLED_LAUNCHER");
    Ok(())
}

// 独立子进程从 stdin 读取所有给定事件，stdout 仅供协议使用。
fn complete(command: &mut Command, events: &[Value]) -> io::Result<Output> {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut pipe = child.stdin.take().ok_or_else(|| io::Error::other("没有日志提交管道"))?;
    // 写者按行解帧，配置助手则把换行当作单个 JSON 对象后的空白。
    for event in events {
        writeln!(pipe, "{event}")?;
    }
    // 写端关闭后等待两个输出队列排空；stdout 只用于协议。
    drop(pipe);
    child.wait_with_output()
}

// 使用同一业务消息输入两个入口，检验来源门限而非调用方文案。
fn entry(level: &str, name: &str) -> Value {
    json!({"level":level,"module":"view","event":name,"message":name,"code":"ROUTE","line":12,
           "file":"src/App.vue","taskId":"task-42","durationMs":73,"cause":"底层读取失败","stack":"a\nb"})
}

// 只枚举固定目录中的会话日志；目录条目的读取错误必须保留，不能误判为没有日志。
fn session_parts(home: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(home.join(".SSMT4-Linux/logs"))? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "log") {
            paths.push(path);
        }
    }
    Ok(paths)
}

// 没有日志和意外分出多个会话都是失败，不能随意挑选一个文件。
fn session_path(home: &Path) -> io::Result<PathBuf> {
    let paths = session_parts(home)?;
    let [path]: [PathBuf; 1] = paths
        .try_into()
        .map_err(|paths: Vec<PathBuf>| io::Error::other(format!("应仅有一个会话日志，实际找到 {} 个：{paths:?}", paths.len())))?;
    Ok(path)
}

// 必须实际取得独占锁，而非仅以原写者退出推断它已释放。
fn assert_unlocked(path: &Path) -> io::Result<()> {
    let file = fs::File::open(path)?;
    file.try_lock().map_err(|error| io::Error::other(format!("无法取得 {} 的锁：{error}", path.display())))
}

fn paired_records(saved: Vec<u8>, terminal: &[u8]) -> io::Result<String> {
    // 两端都必须是合法 UTF-8；无损比较可发现格式分歧和绕过宿主的输出。
    let text = String::from_utf8(saved).map_err(io::Error::other)?;
    let terminal = std::str::from_utf8(terminal).map_err(io::Error::other)?;
    assert_eq!(text, terminal);
    let line_format = regex::Regex::new(r"^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3} (DEBUG|INFO|WARNING|ERROR) \[[a-z0-9_.-]+\] .+$")
        .map_err(io::Error::other)?;
    assert!(text.lines().all(|line| line_format.is_match(line)), "{text}");
    Ok(text)
}

// 只在两端都健康的用例中要求全文一致；故障用例单独检验允许缺失的字节。
fn saved_session(home: &Path, output: &Output) -> io::Result<String> {
    let bytes = fs::read(session_path(home)?)?;
    paired_records(bytes, &output.stderr)
}

#[test]
fn dev_and_production_keep_one_global_stream_with_source_thresholds() -> TestResult {
    for development in [false, true] {
        // 两种模式各用空目录，防止另一种模式留下的文件掩盖本次会话缺失。
        let home = tempfile::tempdir()?;
        let output = write_in_mode(home.path(), development)?;
        assert!(output.status.success(), "{output:?}");
        let path = session_path(home.path())?;
        let bytes = fs::read(&path)?;
        let text = paired_records(bytes, &output.stderr)?;
        check_thresholds(&text, development);
        check_handshake(&output.stdout, &path)?;
    }
    Ok(())
}

fn write_in_mode(home: &Path, development: bool) -> io::Result<Output> {
    let mut app = command(home);
    // 此处只切换日志门限，不启动工作树或桌面宿主。
    if development {
        app.env("SSMT4_DESKTOP_PORT", "3000");
    }
    complete(
        &mut app,
        &[
            entry("DEBUG", "frontend-hidden-debug"),
            entry("INFO", "frontend-operation"),
            entry("WARNING", "frontend-visible"),
            json!({"native": entry("INFO", "backend-info")}),
            json!({"native": entry("DEBUG", "backend-debug")}),
            json!({"external": {"module":"graphics.dxvk","level":"INFO","event":"output","message":"DXVK: v3.1.1"}}),
            json!({"external": {"module":"runtime.proton","level":"FATAL","event":"output","message":"Proton: failed"}}),
            json!({"electron": {"module":"chromium","level":"WARNING","event":"output","message":"Chromium warning"}}),
        ],
    )
}

// 页面操作在两种模式下都有记录，页面调试输出仍不进入会话。
fn check_thresholds(text: &str, development: bool) {
    assert!(!text.contains("frontend-hidden-"));
    assert_eq!(text.contains("DEBUG [core] backend-debug"), development);
    for message in [
        "INFO [frontend] frontend-operation",
        "WARNING [frontend] frontend-visible",
        "INFO [core] backend-info",
        "INFO [graphics.dxvk] DXVK: v3.1.1",
        "ERROR [runtime.proton] Proton: failed",
        "WARNING [electron.chromium] Chromium warning",
    ] {
        assert!(text.contains(message), "缺少 {message}：{text}");
    }
}

// 握手中的会话号必须与唯一的磁盘文件一致，后续 stdout 只能出现协议回执。
fn check_handshake(stdout: &[u8], path: &Path) -> TestResult {
    let text = std::str::from_utf8(stdout)?;
    let mut lines = text.lines();
    let greeting = lines.next().ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "日志写者没有发送握手"))?;
    let hello: Value = serde_json::from_str(greeting)?;
    assert_eq!(hello["levels"], json!(["DEBUG", "INFO", "WARNING", "ERROR"]));
    let id = hello["sessionId"].as_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("握手缺少会话号：{hello}")))?;
    // 文件名日期可能跨过 UTC 午夜，只核对日期字段边界和完整会话号。
    let suffix = format!("-[{id}].log");
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("无效的会话文件名：{path:?}")))?;
    assert!(name.strip_suffix(&suffix).is_some_and(|date| date.len() == 10), "{name}");
    assert!(lines.all(|line| line == "ok"), "{text}");
    Ok(())
}
