//! 只在 Cargo 测试二进制提供异常载荷，生产入口没有制造 panic 的命令。
use serde_json::Value;
use std::{env, io, process::Command};

const CHILD: &str = "SSMT4_TEST_HELPER_PANIC";
const TEST_NAME: &str = "helper_reply::panic_tests::helper_child";
const ID: &str = "bde2f303-829b-476a-87b1-03056e5d1db0";

#[test]
fn helper_child() {
    let Ok(mode) = env::var(CHILD) else { return };
    // 与生产 main 共用钩子安装；测试注入仅发生在安装结束之后。
    super::start();
    match mode.as_str() {
        "oversized" => panic!("{}😀{}", "x".repeat(510), "太长".repeat(2000)),
        "non-string" => std::panic::panic_any(42),
        "locked" => panic_with_stderr_locked(),
        _ => panic!("测试助手异常"),
    }
}

fn panic_with_stderr_locked() {
    // 真实诊断帧不能等待由另一个线程持有的 stderr 锁，也不能粘在此前未结束的原文行后。
    eprint!("非协议 stderr");
    let _stderr = io::stderr().lock();
    let result = std::thread::spawn(|| panic!("测试助手异常")).join();
    assert!(result.is_err());
    // 第二次展开让进程失败，但首条 panic 是该操作的唯一原生故障。
    panic!("测试重复异常");
}

fn isolated(mut command: Command) -> io::Result<(tempfile::TempDir, Command)> {
    let home = tempfile::tempdir()?;
    // 不改测试框架的全局环境，也不带入开发者已有的诊断标记。
    command
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env_remove(CHILD)
        .env_remove("SSMT4_NATIVE_LOG_PIPE")
        .env_remove("SSMT4_OPERATION_ID")
        .env("RUST_BACKTRACE", "0");
    Ok((home, command))
}

#[test]
fn helper_panic_keeps_diagnosis() -> io::Result<()> {
    let (home, mut node) = isolated(Command::new("node"))?;
    // Node 的子进程 stderr 使用套接字；用真实桌面边界验证操作号与故障现场都可达。
    let result = node
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/logging/fixtures/helper-panic.mjs"))
        .arg(env::current_exe()?)
        .args([TEST_NAME, file!()])
        .output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert!(home.path().read_dir()?.next().is_none());
    Ok(())
}

#[test]
fn helper_panic_is_bounded_on_a_fifo() -> Result<(), Box<dyn std::error::Error>> {
    let (_home, mut child) = isolated(Command::new(env::current_exe()?))?;
    let result = child
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD, "oversized")
        .env("SSMT4_NATIVE_LOG_PIPE", "1")
        .env("SSMT4_OPERATION_ID", ID)
        .output()?;
    assert_eq!(result.status.code(), Some(101));
    let stderr = std::str::from_utf8(&result.stderr)?.trim();
    // 只应输出单条 JSON；超长文本保留 UTF-8 边界，不能因截断丢掉帧。
    let panic: Value = serde_json::from_str(stderr)?;
    assert_eq!(panic["operationId"], ID);
    assert_eq!(panic["file"], file!());
    assert_eq!(panic["cause"], "x".repeat(510));
    assert!(result.stderr.len() <= 4096);
    Ok(())
}
