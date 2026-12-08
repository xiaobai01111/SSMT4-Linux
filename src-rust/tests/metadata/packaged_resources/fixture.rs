//! 用空 HOME 和独立分发目录启动真实宿主，窗口探针只在无图形环境下接收握手。
use crate::{Home, Result, read_fixture, write_fixture};
use anyhow::Context;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub(super) const GAMES: [&str; 2] = ["alpha", "beta"];
pub(super) const PACKAGE_FILES: [&str; 4] = ["sources.toml", "icon.png", "manifests/index.json", "manifests/package.json"];
pub(super) const PROGRAM: &str = "SSMT4-Linux/sources.toml";
// 与套件其余用例一样不依赖系统显示服务；读不到握手或等不到退出都算失败。
const DEADLINE: Duration = Duration::from_secs(8);
// 两个包复用完整的一像素 PNG，仍由生产代码逐文件核对交付摘要。
const ICON: &[u8] = b"\x89PNG\x0d\x0a\x1a\x0a\
\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x00\x00\x00\x00\x3a\x7e\x9bU\
\x00\x00\x00\x0aIDATx\x9cc\x60\x00\x00\x00\x02\x00\x01H\xaf\xa4q\
\x00\x00\x00\x00IEND\xaeB\x60\x82";

pub(super) struct Fixture {
    pub(super) home: Home,
    pub(super) distribution: TempDir,
}

impl Fixture {
    pub(super) fn new() -> Result<Self> {
        let home = Home::new()?;
        // 分发目录不在 HOME 内，不能被误当成玩家既有资源。
        let distribution = tempfile::tempdir().context("创建独立分发目录")?;
        let root = distribution.path().join("resource");
        for folder in ["resource", "SSMT4-Linux"] {
            fs::create_dir_all(root.join(folder)).with_context(|| format!("创建分发目录 {folder}"))?;
        }
        // 关闭网络源；生产引导仍须从发布目录初始化总索引和包。
        write_fixture(root.join("resource/sources.toml"), b"version = '1.0.0'\nfiles = []\nsources = []\n")?;
        write_fixture(root.join(PROGRAM), b"version = '1.0.0'\nsources = []\n")?;
        for game in GAMES {
            package(&root.join("Game").join(game), game)?;
        }
        let contents = fs::read_dir(home.0.path()).context("查看首次启动前的 HOME")?;
        assert_eq!(contents.count(), 0, "首次启动必须使用空 HOME");
        Ok(Self { home, distribution })
    }

    pub(super) fn resources(&self) -> PathBuf {
        self.home.root().join("resource")
    }

    fn command(&self) -> Command {
        let mut command = self.home.command();
        // 助手与正常桌面同样从 cwd 找分发树，临时会话目录也不落在真实 HOME。
        command.current_dir(self.distribution.path()).env("TMPDIR", self.home.0.path());
        command
    }

    pub(super) fn json(&self, args: &[&str], body: Option<&Value>) -> Result<Value> {
        let mut process = Process::start(self.command().args(args))?;
        if let Some(body) = body {
            serde_json::to_writer(process.input()?, body).with_context(|| format!("提交宿主请求 {args:?}"))?;
        }
        // 普通助手先读到 EOF；会话助手则必须保留输入直到关闭确认。
        // 请求出错时同样由 Process 回收持有布局租约的宿主。
        drop(process.child.stdin.take());
        let response = process.receive()?;
        process.finish()?;
        Ok(response)
    }

    pub(super) fn session(&self) -> Result<Session<'_>> {
        let mut process = Process::start(self.command().arg("metadata-session"))?;
        let hello = process.receive()?;
        self.assert_ready(&hello);
        assert_eq!(hello["profile"], json!(self.home.root().join("electron")), "{hello}");
        // 复用真实档案路径；只模拟 Chromium 首次打开 IndexedDB 后的目录存在性。
        fs::create_dir_all(self.home.root().join("electron/IndexedDB")).context("建立测试 Chromium 存储目录")?;
        Ok(Session { fixture: self, process, hello })
    }

    pub(super) fn desktop(&self) -> Result {
        let probe = self.distribution.path().join("window-probe");
        // 读完原生日志问候再退出，避免窗口比宿主日志线程抢先关闭套接字。
        // 不提交虚假的页面关闭确认；完整关闭由会话助手用例覆盖。
        let script = br#"#!/bin/sh
set -eu
IFS= read -r log_hello
original=$HOME/.SSMT4-Linux/electron
test "$1" = "--user-data-dir=$SSMT4_METADATA_PROFILE"
test "$original" != "$SSMT4_METADATA_PROFILE"
test "$original" -ef "$SSMT4_METADATA_PROFILE"
printf '%s' "$SSMT4_METADATA_HANDSHAKE" > window-handshake.json
"#;
        write_fixture(&probe, script)?;
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).context("启用无图形窗口探针")?;
        Process::start(self.command().env("SSMT4_ELECTRON", probe).arg("desktop"))?.finish()?;
        let handshake = read_fixture(self.distribution.path().join("window-handshake.json"))?;
        self.assert_ready(&serde_json::from_slice(&handshake).context("解析窗口实际收到的握手")?);
        Ok(())
    }

    // 正常模式本身不代表业务库就绪；还要排除不可用告警和替代 Chromium 档案。
    fn assert_ready(&self, hello: &Value) {
        assert_eq!(hello["mode"], "normal", "{hello}");
        assert_eq!(hello["databaseReady"], true, "{hello}");
        assert_eq!(hello["resourceMissing"], false, "{hello}");
        assert_eq!(hello["observeBrowser"], true, "{hello}");
        assert!(hello["reason"].is_null(), "{hello}");
    }
}

fn package(path: &Path, id: &str) -> Result {
    fs::create_dir_all(path.join("manifests")).with_context(|| format!("为随包游戏 {id} 创建清单目录"))?;
    let [config, icon, catalog, descriptor] = PACKAGE_FILES;
    let sources = format!("version=7\ntype='game'\nid='{id}'\ngame='{id}'\n[entrypoints]\ncatalog='{catalog}'\nicon='{icon}'\n");
    let index = serde_json::to_vec(&json!({"schema":2,"type":"game-install","gameId":id,"releases":[]}))?;
    let mut files = Vec::new();
    // 从实际发布的字节生成摘要，故障用例只改活动副本，不改发布清单。
    for (name, bytes) in [(config, sources.as_bytes()), (icon, ICON), (catalog, index.as_slice())] {
        write_fixture(path.join(name), bytes)?;
        files.push(json!({"path":name,"sha256":digest(bytes),"size":bytes.len()}));
    }
    write_fixture(path.join(descriptor), serde_json::to_vec(&json!({"schema":1,"type":"game","id":id,"files":files}))?)
}

pub(super) fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) struct Session<'a> {
    fixture: &'a Fixture,
    process: Process,
    hello: Value,
}

impl Session<'_> {
    pub(super) fn observe(&self, phase: &str) -> Result<Value> {
        let id = self.hello["sessionId"].as_str().context("会话握手缺少 ID")?;
        let bookmarks = json!({"formatVersion":1,"links":[{"id":1,"name":"本轮书签","url":"https://example.invalid/"}]});
        let body = json!({"records":{"bookmarks":bookmarks},"unreadable":[],"credentials":[]});
        self.fixture.json(&["ui-metadata", "browser-observe", id, "file://", phase], Some(&body))
    }

    pub(super) fn finish(mut self) -> Result<Value> {
        let report = self.observe("close")?;
        // 页面封存成功不等于宿主关闭；最后发送桌面实际使用的确认词。
        self.process.input()?.write_all(b"closed\n").context("确认浏览器已封存本轮现场")?;
        self.process.finish()?;
        Ok(report)
    }
}

// 套接字让首行等待有界，不依赖轮询 stdout 或关闭输入来催出会话握手。
struct Process {
    child: Child,
    output: BufReader<UnixStream>,
}

impl Process {
    fn start(command: &mut Command) -> Result<Self> {
        let (read, write) = UnixStream::pair().context("分配测试宿主的握手通道")?;
        // 等真实首行，资源锁回退到阻塞时仍能结束用例并回收助手。
        read.set_read_timeout(Some(DEADLINE)).context("限制宿主首行等待时间")?;
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::from(OwnedFd::from(write)))
            .spawn()
            .with_context(|| format!("启动测试宿主 {command:?}"))?;
        Ok(Self { child, output: BufReader::new(read) })
    }

    fn input(&mut self) -> Result<&mut ChildStdin> {
        Ok(self.child.stdin.as_mut().context("测试宿主缺少标准输入")?)
    }

    fn receive(&mut self) -> Result<Value> {
        let mut line = String::new();
        self.output.read_line(&mut line).context("等待测试宿主 JSON 回执")?;
        Ok(serde_json::from_str(&line).with_context(|| format!("测试宿主未返回合法 JSON：{line}"))?)
    }

    fn finish(mut self) -> Result {
        drop(self.child.stdin.take());
        let end = Instant::now() + DEADLINE;
        // 不能先归还资源锁来解开退出；必须在仍持锁的窗口内观察退出状态。
        while Instant::now() < end {
            if let Some(status) = self.child.try_wait().context("收取测试宿主退出状态")? {
                assert!(status.success(), "测试宿主退出失败：{status}");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "测试宿主退出超时").into())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // 失败路径也必须收割进程，宿主派生的窗口探针随宿主终止。
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let killed = self.child.kill();
            if let Err(error) = self.child.wait().and(killed) {
                eprintln!("回收测试宿主失败：{error}");
            }
        }
    }
}
