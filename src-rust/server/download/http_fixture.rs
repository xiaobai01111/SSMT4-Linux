//! 每个用例有自己的端口、测试 CA、场景和日志。Drop 负责结束并回收服务进程。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

pub struct Fixture {
    dir: TempDir,
    child: Child,
    ports: Vec<u16>,
}

impl Fixture {
    pub fn new(plan: &str) -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let scenario = fs::write(dir.path().join("scenario.json"), plan);
        scenario.map_err(|e| io::Error::new(e.kind(), format!("测试服务器场景写入失败：{e}")))?;
        // 测试数据和服务器脚本分开保存，退出后临时目录会被回收。
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("src-rust/tests/fixtures/http/download_server.py");
        let diagnostic = fs::File::create_new(dir.path().join("server.stderr"))?;
        let child = Command::new("python3")
            .arg("-B")
            .arg(script)
            .arg(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(diagnostic)
            .spawn()?;
        // 启动失败也通过 Drop 回收已经创建的 Python 子进程。
        let mut fixture = Self { dir, child, ports: Vec::new() };
        let ports = fixture.read_when_available("ports")?;
        fixture.ports = ports.lines().map(str::parse::<u16>).map(|p| p.map_err(io::Error::other)).collect::<io::Result<_>>()?;
        Ok(fixture)
    }

    /// 不依赖固定的启动延迟。进程提前退出应立即使测试失败。
    pub fn read_when_available(&mut self, name: &str) -> io::Result<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let path = self.path(name);
        while !path.exists() {
            if self.child.try_wait()?.is_some() || Instant::now() >= deadline {
                let diagnostic = fs::read_to_string(self.path("server.stderr"))?;
                return Err(io::Error::other(format!("等待 HTTP 夹具 {name} 失败：{diagnostic}")));
            }
            thread::sleep(Duration::from_millis(10));
        }
        fs::read_to_string(path)
    }

    /// 屏障、端口和测试证书均由同一用例持有。
    pub fn path(&self, leaf: &str) -> PathBuf {
        self.dir.path().join(leaf)
    }

    /// 第一个端口是 HTTP，另外两个使用同一测试 CA 签发的不同 SAN。
    pub fn url(&self, index: usize, route: &str) -> String {
        let scheme = if index == 0 { "http" } else { "https" };
        format!("{scheme}://127.0.0.1:{}{route}", self.ports[index])
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // kill 与自然退出可以竞争；无论发送信号是否成功都回收子进程。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
