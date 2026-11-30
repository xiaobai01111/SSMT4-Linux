//! 原档案只在专用 Electron 子进程中打开。命令行不传恢复值，不启动普通业务窗口。
//! 开发环境和打包环境有不同的 Electron 入口，接受的来源仍由宿主先验证。
//! 通信文件独立于档案和恢复库，进程退出后才读取成功的回执。
use super::{
    identity::{Endpoint, FILE_ORIGIN},
    payload::{Records, read_json},
    unavailable,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Seek},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use url::Url;

const SITE_INDEX: &str = ".output/public/index.html";
const SCRIPT: &str = "electron/desktop/browser-maintenance.mjs";
// 上限涵盖打开档案、读/写事务和完整回读，与界面退出时长无关。
const WORKER_WAIT: Duration = Duration::from_secs(15);

/// before / after 的 null 表示无原值或明确删除；仅预检携带 verifyOnly。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Change<'a> {
    pub role: &'a str,
    pub before: Option<&'a Value>,
    pub after: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_only: Option<bool>,
}

// 选用的页面 URL 来自宿主配置和已验证来源，而不是恢复请求中的字段。
#[derive(Serialize)]
struct Request<'a> {
    page: &'a str,
    change: Option<Change<'a>>,
}

/// 自动发现旧静态档案前确认桌面页存在，不能因进程启动失败凭空播种。
pub(super) fn installed_page() -> bool {
    Distribution::resolve().is_ok_and(|dist| dist.root.join(SITE_INDEX).is_file())
}

/// 无论只是读还是执行修改，子进程返回的完整快照都要重新通过 Rust 校验。
pub(super) fn run(endpoint: Endpoint<'_>, change: Option<Change<'_>>) -> io::Result<Records> {
    let distribution = Distribution::resolve()?;
    let page = distribution.page(endpoint.origin.address)?;
    let request = Request { page: &page, change };
    let mut output = distribution.invoke(&endpoint.profile.path, request)?;
    output.rewind()?;
    let records: Records = read_json(output)?;
    records.validate()?;
    Ok(records)
}

struct Distribution {
    root: PathBuf,
    installed: bool,
}

// 旧发布包可整个移动；不能从构建机目录或命令调用现场寻找维护脚本。
fn bundle_root(exe: &Path) -> Option<&Path> {
    exe.ancestors().nth(3).filter(|_| exe.ends_with("target/release/ssmt4-linux"))
}

impl Distribution {
    // 安装目录相对自己的可执行文件定位，不使用用户提交的候选路径。
    fn resolve() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let bin = exe.parent().filter(|path| path.file_name().is_some_and(|name| name == "bin"));
        if let Some(bin) = bin {
            let root = bin.parent().ok_or_else(unavailable)?.to_owned();
            return Ok(Self { root, installed: true });
        }
        let root = match bundle_root(&exe) {
            Some(root) => root.to_owned(),
            None if cfg!(debug_assertions) => PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            None => return Err(unavailable()),
        };
        Ok(Self { root, installed: false })
    }

    // 打包时仅查包内运行时，开发配置中的显式路径必须是绝对路径。
    fn executable(&self) -> io::Result<OsString> {
        if self.installed {
            let runtime =
                ["runtime/electron-wrapper", "runtime/electron"].into_iter().map(|path| self.root.join(path)).find(|path| path.is_file());
            return runtime.map(PathBuf::into_os_string).ok_or_else(unavailable);
        }
        match std::env::var_os("SSMT4_ELECTRON") {
            Some(path) if Path::new(&path).is_absolute() => Ok(path),
            None => Ok("electron".into()),
            _ => Err(unavailable()),
        }
    }

    // 开发 HTTP 页面必须使用相同 origin；静态页面以打包页面路径建立 file:// 上下文。
    fn page<'a>(&self, origin: &'a str) -> io::Result<std::borrow::Cow<'a, str>> {
        if origin == FILE_ORIGIN {
            let page = Url::from_file_path(self.root.join(SITE_INDEX)).map_err(|_| unavailable())?;
            return Ok(page.to_string().into());
        }
        Ok(origin.into())
    }

    fn invoke(&self, profile: &Path, request: Request<'_>) -> io::Result<File> {
        let script = self.root.join(SCRIPT);
        if !script.is_file() {
            return Err(unavailable());
        }
        let electron = self.executable()?;
        let mut profile_arg = OsString::from("--user-data-dir=");
        profile_arg.push(profile);
        // 临时文件避免管道背压；不用日志转发任何 Chromium 读写内容。
        let mut input = tempfile::tempfile()?;
        serde_json::to_writer(&mut input, &request)?;
        input.rewind()?;
        let output = tempfile::tempfile()?;
        let mut child = Command::new(electron)
            .current_dir(&self.root)
            .arg(profile_arg)
            .arg(script)
            .env("SSMT4_BROWSER_MAINTENANCE_PROFILE", profile)
            .env_remove("ELECTRON_RUN_AS_NODE")
            .env_remove("NODE_OPTIONS")
            .env_remove("SSMT4_LOG_SOCKET")
            .env_remove("SSMT4_PROTON_SOCKET")
            .env_remove("SSMT4_METADATA_HANDSHAKE")
            .stdin(input)
            .stdout(output.try_clone()?)
            .stderr(Stdio::null())
            .spawn()?;
        wait(&mut child)?;
        Ok(output)
    }
}

// 无论超时还是监控失败都回收进程，不能让维护继续时仍有子进程持有原档案。
fn wait(child: &mut Child) -> io::Result<()> {
    let deadline = Instant::now() + WORKER_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success().then_some(()).ok_or_else(unavailable),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            _ => return stop(child),
        }
    }
}

// 尝试回收即使终止请求失败，外层只暴露可操作的档案不可用状态。
fn stop(child: &mut Child) -> io::Result<()> {
    let terminated = child.kill();
    let reaped = child.wait();
    terminated.and(reaped).map_err(|_| unavailable())?;
    Err(unavailable())
}

#[test]
fn shipped_bundle_root_follows_the_relocated_binary() {
    let moved = Path::new("/mnt/应用 副本");
    assert_eq!(bundle_root(&moved.join("target/release/ssmt4-linux")), Some(moved));
    assert_eq!(bundle_root(&moved.join("unrelated/release/ssmt4-linux")), None);
}
