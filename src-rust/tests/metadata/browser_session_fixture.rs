//! 真实会话与离线探查共享同一隔离档案，读写顺序由进程回执而非时钟确定。
#[path = "../fixtures/runtime.rs"]
mod runtime_fixture;
use super::{Home, KIND, Result, write_fixture};
use anyhow::Context;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
};

// 维护进程按来源返回完整现场，验证指令只回读，实际写入指令才替换夹具。
// 即使读数不可用也先记下请求；用例不等待真实超时就能发现错误派生。
const WORKER: &str = r#"#!/bin/sh
set -eu
request=$(cat)
printf '%s\n' "$request" >> "$HOME/browser-requests"
case "$request" in
  *'"page":"file://'*) state="$HOME/browser-static.json" ;;
  *'"page":"http://127.0.0.1:'*) state="$HOME/browser-loopback.json" ;;
  *) exit 1 ;;
esac
case "$request" in
  *'"change":null'*|*'"verifyOnly":true'*) ;;
  *) cp "$HOME/browser-restored.json" "$state" ;;
esac
exec cat "$state"
"#;

pub(super) fn browser_home() -> Result<Home> {
    let mut home = Home::new()?;
    // 每个 HOME 独立的安装外壳可在并行测试中提供各自的维护进程。
    let bundle = home.0.path().join("bundle");
    for dir in ["bin", "runtime", "electron/entry"] {
        fs::create_dir_all(bundle.join(dir))?;
    }
    // 从临时安装布局解析真正的助手入口；不用工作树静态生成物或系统 Electron。
    let binary = bundle.join("bin/ssmt4-linux");
    // 跨卷时由独立进程复制；其他并行测试派生的进程不会短暂继承此可写 FD。
    if fs::hard_link(&home.1, &binary).is_err() {
        let copied = Command::new("cp").arg("--").arg(&home.1).arg(&binary).status()?;
        if !copied.success() {
            return Err(format!("复制桌面测试助手失败：{copied}").into());
        }
    }
    home.1 = binary;
    // 恢复草稿、工具与目录同样需要此安装包自己的声明，禁止回退工作树。
    runtime_fixture::install(&bundle.join("resource"))?;
    // 保留维护入口哨兵，只有 Chromium 档案的读写由小型进程夹具提供。
    let script = "electron/entry/browser-maintenance.mjs";
    fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(script), bundle.join(script))?;
    // 执行权限与真实安装一致，避免依赖宿主环境如何调用 shell。
    let worker = bundle.join("runtime/electron-wrapper");
    write_fixture(&worker, WORKER)?;
    fs::set_permissions(worker, fs::Permissions::from_mode(0o700))?;
    Ok(home)
}

pub(super) struct Session<'a> {
    pub(super) home: &'a Home,
    origin: &'static str,
    child: Child,
    pub(super) hello: Value,
}

impl<'a> Session<'a> {
    pub(super) fn start(home: &'a Home, origin: &'static str) -> Result<Self> {
        // 临时档案也限制在夹具 HOME，方便校验异常退出的清理边界。
        let child = home
            .command()
            .env("TMPDIR", home.0.path())
            .arg("metadata-session")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("启动浏览器会话助手")?;
        let mut session = Self { home, origin, child, hello: Value::Null };
        let stdout = session.child.stdout.take().context("会话助手缺少标准输出")?;
        let mut line = String::new();
        // 等真实首行再读取来源；进程继续持有布局租约，不提前模拟会话结束。
        BufReader::new(stdout).read_line(&mut line)?;
        session.hello = serde_json::from_str(&line).context("会话助手未返回握手")?;
        Ok(session)
    }

    pub(super) fn normal(home: &'a Home, origin: &'static str) -> Result<Self> {
        let session = Self::start(home, origin)?;
        assert_eq!(session.hello["mode"], "normal", "{}", session.hello);
        // 不能把临时恢复档案误认成允许上传可信读数的活动档案。
        assert_eq!(session.hello["profile"], json!(home.profile()));
        // 真实 Chromium 首次打开时会建立存储目录；通常启动测试保留这个现场。
        fs::create_dir_all(home.profile().join("IndexedDB"))?;
        Ok(session)
    }

    // 使用首行发回的轮次 ID，走与桌面桥相同的参数和校验入口。
    pub(super) fn observe(&self, phase: &str, records: &Value) -> Result<Value> {
        let id = self.hello["sessionId"].as_str().context("会话助手缺少本轮 ID")?;
        let output = self.home.ok(&["ui-metadata", "browser-observe", id, self.origin, phase], Some(records))?;
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    // 第一轮回读用于建立基线，必须已读取实际可信书签而非空报告。
    pub(super) fn verify_start(&self, records: &Value) -> Result {
        assert_eq!(bookmark(&self.observe("start", records)?, self.origin)["state"], "consistent");
        Ok(())
    }

    pub(super) fn finish(mut self, sealed: Option<&Value>) -> Result {
        let status = if let Some(records) = sealed {
            self.observe("close", records)?;
            self.exit_after_seal()?
        } else {
            // 没有页面封存回执时用 EOF，和实际重启失败握手的窗口一样。
            drop(self.child.stdin.take());
            self.child.wait()?
        };
        assert!(status.success(), "{status}");
        Ok(())
    }

    // 已封存的读数还不是干净退出；宿主收到确认后才检查关闭前身份。
    pub(super) fn exit_after_seal(mut self) -> Result<ExitStatus> {
        let mut stdin = self.child.stdin.take().context("会话助手缺少标准输入")?;
        stdin.write_all(b"closed\n")?;
        drop(stdin);
        Ok(self.child.wait()?)
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // 断言失败也要释放租约和临时档案。
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let killed = self.child.kill();
            if let Err(error) = self.child.wait().and(killed) {
                eprintln!("回收浏览器会话助手失败：{error}");
            }
        }
    }
}

// 只改同一条书签的名称，保持 ID 和 URL 的身份不变。
pub(super) fn records(name: &str) -> Value {
    let value = json!({"formatVersion":1,"links":[{"id":1,"name":name,"url":"https://example.invalid/"}]});
    json!({"records":{"bookmarks":value},"unreadable":[],"credentials":[]})
}

// 报告用来源摘要而非 URL 关联可信书签；同一角色可以在两种来源各有一份。
pub(super) fn key(origin: &str) -> String {
    digest(origin.as_bytes())
}

pub(super) fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

// 同一键可能有备份候选，此夹具只断言可信行。
pub(super) fn bookmark<'a>(report: &'a Value, origin: &str) -> &'a Value {
    let key = key(origin);
    report["items"]
        .as_array()
        .expect("助手报告应包含条目")
        .iter()
        .find(|row| row["kind"] == KIND && row["key"] == key && row["source"] == "trusted")
        .unwrap_or_else(|| panic!("报告缺少 {origin} 的可信书签: {report}"))
}

// 读数延后时不能保留上一轮的动作。
pub(super) fn assert_pending(report: &Value, origin: &str) {
    let pending = bookmark(report, origin);
    assert_eq!(pending["state"], "runtime-pending", "{origin}");
    assert_eq!(pending["actions"], json!([]), "{origin}");
}

// 通过真正的第一次启动建立可信头，随后封存的读数不具有接受变更的权限。
pub(super) fn seed_origin(home: &Home, origin: &'static str, (first, last): (&Value, &Value)) -> Result {
    let session = Session::normal(home, origin)?;
    session.verify_start(first)?;
    session.finish(Some(last))
}

// 检查进程收到的请求顺序，不接受仅返回「成功」的伪回读。
pub(super) fn requests(home: &Home) -> Result<Vec<Value>> {
    let trace = fs::read_to_string(home.0.path().join("browser-requests"))?;
    Ok(trace.lines().map(serde_json::from_str).collect::<serde_json::Result<_>>()?)
}
