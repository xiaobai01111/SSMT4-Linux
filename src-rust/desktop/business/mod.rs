//! 只在本轮桌面开放业务助手，助手仍在宿主原有的挂载视图内运行。
//! 每个连接只接受一个已验证的操作；普通客户端不能选择可执行文件、运行时或数据布局。
mod relay;
mod request;
#[cfg(test)]
mod tests;

use request::Request;
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::Permissions,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
            process::ExitStatusExt,
        },
    },
    path::Path,
    process::{Command, ExitCode},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const MARKER: &str = "SSMT4_DESKTOP_BUSINESS";
const RUNTIME_NODE: &str = "SSMT4_RUNTIME_NODE";
const NATIVE_LOG: &str = "SSMT4_NATIVE_LOG_PIPE";
const OPERATION_ID: &str = "SSMT4_OPERATION_ID";
const GAME_EVENTS: &str = "SSMT4_GAME_LOG_FD";
const DISPLAY_SIZE: &str = "SSMT4_GAME_DISPLAY_SIZE";
const RESOURCE_PROGRESS: &str = "SSMT4_RESOURCE_PROGRESS";
const DESKTOP_PORT: &str = "SSMT4_DESKTOP_PORT";
const SOCKET: &str = "business.sock";
// 上限覆盖仍占用连接的助手；完成者在接入下一请求前从表中回收。
const CLIENTS: usize = 24;
const STALL: Duration = Duration::from_secs(1);
// 套接字每次读写有短时限，完整上传另有总时限，不能靠分片维持占用。
const UPLOAD: Duration = Duration::from_secs(10);

// 来源匹配和助手环境都使用同一窗口握手，不接受单次请求改写。
pub(super) struct WindowAccess<'a> {
    pub(super) port: Option<u16>,
    pub(super) database_ready: bool,
    pub(super) browser_session: Option<&'a str>,
}

pub(super) fn with_service<T>(runtime: &OsStr, access: WindowAccess<'_>, run: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let runtime = resolve_runtime(runtime)?;
    // 限制套接字父目录权限，资格凭据不通过一次性的普通文件发布。
    let dir = tempfile::Builder::new().permissions(Permissions::from_mode(0o700)).tempdir()?;
    let address = std::path::absolute(dir.path().join(SOCKET))?;
    let listener = UnixListener::bind(&address)?;
    listener.set_nonblocking(true)?;
    let key = Uuid::new_v4();
    // 保密凭据不出现在绑定的套接字名称和磁盘中。
    let endpoint = address.join(key.simple().to_string());
    let service = Service { stopped: AtomicBool::new(false), key, runtime: &runtime, access };
    thread::scope(|scope| {
        let listening = scope.spawn(|| service.serve(listener));
        // 包括窗口启动失败和展开栈在内，都要先通知工作线程，再等待服务结束。
        let stop = Stop(&service.stopped);
        let outcome = run(&endpoint);
        drop(stop);
        let closed = listening.join().map_err(|_| io::Error::other("桌面业务监听线程异常退出"))?;
        let value = outcome?;
        closed?;
        Ok(value)
    })
}

fn resolve_runtime(runtime: &OsStr) -> io::Result<OsString> {
    use rustix::fs::{Access, AtFlags, CWD, accessat};
    let path = Path::new(runtime);
    // 已安装的 Flatpak 使用 Chromium 包装器，但 Node 模式与 process.execPath 一样使用真实二进制。
    let packaged = env::var_os("SSMT4_INSTALLED_LAUNCHER").is_some() && path.file_name() == Some(OsStr::new("electron-wrapper"));
    if path.is_absolute() {
        return Ok(if packaged { path.with_file_name("electron").into_os_string() } else { runtime.to_owned() });
    }
    let search = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    // 先核对普通文件和实际执行权限，再固定首次找到的绝对路径。
    let executable = env::split_paths(&search)
        .map(|dir| dir.join(path))
        .find(|path| path.is_file() && accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).is_ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "找不到桌面 Electron 运行时"))?;
    Ok(std::path::absolute(executable)?.into_os_string())
}

// 释放前发布停止标志，让读循环和接入线程看到同一次关窗。
struct Stop<'a>(&'a AtomicBool);
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

// 运行时、来源和资格凭据都是本轮不可变信息，工作线程只借用。
struct Service<'a> {
    stopped: AtomicBool,
    key: Uuid,
    runtime: &'a OsStr,
    access: WindowAccess<'a>,
}

impl Service<'_> {
    fn serve(&self, listener: UnixListener) -> io::Result<()> {
        thread::scope(|scope| {
            // 监听器自身出错也要先停止现有上传，不能让隐式 join 等待失联窗口。
            let _stop = Stop(&self.stopped);
            self.accept_requests(listener, scope)
        })
    }

    fn accept_requests<'scope>(&'scope self, listener: UnixListener, scope: &'scope thread::Scope<'scope, '_>) -> io::Result<()> {
        // 不跨窗口共享线程列表，收尾时由本轮作用域等待仍在执行的助手。
        let mut workers = Vec::new();
        while !self.stopped.load(Ordering::Acquire) {
            let Some(stream) = accept_ready(&listener)? else { continue };
            reap_finished(&mut workers);
            if workers.len() >= CLIENTS || !same_user(&stream)? || self.stopped.load(Ordering::Acquire) {
                continue;
            }
            // 请求失败只关闭该连接；同轮的其他已授权助手仍可运行。
            workers.push(scope.spawn(move || {
                let _ = self.operate(stream);
            }));
        }
        Ok(())
    }

    fn operate(&self, mut stream: UnixStream) -> io::Result<()> {
        stream.set_read_timeout(Some(STALL))?;
        stream.set_write_timeout(Some(STALL))?;
        let (request, operation, input) = self.read_upload(&mut stream)?;
        let command = self.prepare_command(&request, operation);
        let body = if operation.check { relay::Input::Check } else { relay::Input::Bytes(&input) };
        relay::run((command, body), (stream, &self.stopped), (operation.game, request.game_events))
    }

    fn read_upload(&self, stream: &mut UnixStream) -> io::Result<(Request, request::Operation, Vec<u8>)> {
        // 总时限从第一字节认证开始，而不是从可延迟声明的正文开始。
        let mut incoming = Upload { stream, stopped: &self.stopped, deadline: Instant::now() + UPLOAD };
        incoming.authenticate(self.key)?;
        let (request, operation) = incoming.read_header()?;
        verify_browser_request(&request, self.access.port, self.access.browser_session)?;
        // 仅在头部和来源有效后读取正文，长度必须和本轮声明一致。
        let mut input = Vec::new();
        incoming.take(request.input as u64).read_to_end(&mut input)?;
        if input.len() != request.input {
            return Err(invalid());
        }
        Ok((request, operation, input))
    }

    fn prepare_command(&self, request: &Request, operation: request::Operation) -> Command {
        // 固定执行当前宿主而不是客户端或磁盘路径选出的程序。
        let mut command = Command::new("/proc/self/exe");
        command.args(&request.arguments);
        // 不继承窗口、原生回执或下载服务所持有的旧业务入口。
        for key in [
            MARKER,
            RUNTIME_NODE,
            NATIVE_LOG,
            OPERATION_ID,
            GAME_EVENTS,
            DISPLAY_SIZE,
            RESOURCE_PROGRESS,
            DESKTOP_PORT,
            ssmt4_linux::RESOURCE_ENV,
            ssmt4_linux::DESKTOP_DATABASE_UNAVAILABLE,
            ssmt4_linux::proton::SOCKET,
        ] {
            command.env_remove(key);
        }
        self.apply_access(&mut command);
        if operation.runtime {
            command.env(RUNTIME_NODE, self.runtime);
        }
        apply_window_flags(&mut command, request);
        command
    }

    fn apply_access(&self, command: &mut Command) {
        // 与窗口的原生握手保持一致：恢复 UI 可用不意味着业务库已就绪。
        if !self.access.database_ready {
            command.env(ssmt4_linux::DESKTOP_DATABASE_UNAVAILABLE, "1");
        }
        if let Some(port) = self.access.port {
            command.env(DESKTOP_PORT, port.to_string());
            if let Some(root) = ssmt4_linux::development_resources() {
                command.env(ssmt4_linux::RESOURCE_ENV, root);
            }
        }
    }
}

fn accept_ready(listener: &UnixListener) -> io::Result<Option<UnixStream>> {
    use rustix::event::{PollFd, PollFlags, poll};
    let mut fds = [PollFd::new(listener, PollFlags::IN)];
    if rustix::io::retry_on_intr(|| poll(&mut fds, Some(&relay::POLL)))? == 0 {
        return Ok(None);
    }
    // 非阻塞监听的瞬时错误不结束本轮，其余错误交回监督者。
    let accepted = listener.accept();
    match accepted {
        Ok((stream, _)) => Ok(Some(stream)),
        Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => Ok(None),
        Err(error) => Err(error),
    }
}

fn reap_finished(workers: &mut Vec<thread::ScopedJoinHandle<'_, ()>>) {
    let mut i = 0;
    while i < workers.len() {
        if workers[i].is_finished() {
            let _ = workers.swap_remove(i).join();
        } else {
            i += 1;
        }
    }
}

fn apply_window_flags(command: &mut Command, request: &Request) {
    // 这些字段只在头部校验后继承；不是通用环境变量转发。
    if let Some(id) = &request.operation_id {
        command.env(NATIVE_LOG, "1").env(OPERATION_ID, id);
    }
    if let Some(display) = &request.display {
        command.env(DISPLAY_SIZE, format!("{}x{}", display.width, display.height));
    }
    if request.progress {
        command.env(RESOURCE_PROGRESS, "1");
    }
}

fn verify_browser_request(request: &Request, port: Option<u16>, browser_session: Option<&str>) -> io::Result<()> {
    let [command, action, rest @ ..] = request.arguments.as_slice() else { return Ok(()) };
    if command != "ui-metadata" || !action.starts_with("browser-") {
        return Ok(());
    }
    if matches!(action.as_str(), "browser-source-target" | "browser-source-result") {
        if rest.first().map(String::as_str) != browser_session {
            return Err(invalid());
        }
        return Ok(());
    }
    // 该命令的参数形状已经校验；开发工作树只接受这一轮实际端口。
    let origin = match port {
        Some(port) if env::var_os("SSMT4_INSTALLED_LAUNCHER").is_none() => format!("http://127.0.0.1:{port}"),
        _ => "file://".to_owned(),
    };
    if request.arguments[3] != origin {
        return Err(invalid());
    }
    Ok(())
}

struct Upload<'a> {
    stream: &'a mut UnixStream,
    stopped: &'a AtomicBool,
    deadline: Instant,
}

// 每次底层读取前核对停止标志和总期限，防止片段上传绕过连接时限。
impl Read for Upload<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.stopped.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let count = self.stream.read(bytes)?;
        Ok(count)
    }
}

impl Upload<'_> {
    fn authenticate(&mut self, key: Uuid) -> io::Result<()> {
        // 先回传宿主证明，窗口可以在发送任何业务凭据之前拒绝假服务。
        let mut client = [0; 16];
        self.read_exact(&mut client)?;
        let server = Uuid::new_v4();
        self.stream.write_all(server.as_bytes())?;
        self.stream.write_all(&proof(&key, b'H', &client))?;
        let mut reply = [0; 32];
        self.read_exact(&mut reply)?;
        // 双方证明都通过才进入 JSON 解码，下一个字段不是重试用握手。
        verify(&reply, &proof(&key, b'W', server.as_bytes()))
    }

    fn read_header(&mut self) -> io::Result<(Request, request::Operation)> {
        let mut length = [0; 4];
        self.read_exact(&mut length)?;
        let length = u32::from_be_bytes(length) as usize;
        if !(1..=request::HEADER_LIMIT).contains(&length) {
            return Err(invalid());
        }
        // 头部上限与 JSON 字段验证都发生在正文分配前。
        let mut header = vec![0; length];
        self.read_exact(&mut header)?;
        // 坏正文只得到统一的协议错误，不将片段或凭据交给日志。
        let request: Request = serde_json::from_slice(&header).map_err(|_| invalid())?;
        let operation = request.validate()?;
        Ok((request, operation))
    }
}

fn connect_window(endpoint: &Path) -> io::Result<UnixStream> {
    // 套接字路径与会话凭据一起交付，但只有父路径用于本机连接。
    let address =
        endpoint.parent().filter(|parent| parent.is_absolute() && parent.file_name() == Some(OsStr::new(SOCKET))).ok_or_else(invalid)?;
    let token = endpoint.file_name().and_then(OsStr::to_str).filter(|token| token.len() == 32).ok_or_else(invalid)?;
    let key = Uuid::parse_str(token).map_err(|_| invalid())?;
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};
    let socket = socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::NONBLOCK | SocketFlags::CLOEXEC, None)?;
    let connected = connect(&socket, &SocketAddrUnix::new(address)?);
    connected?;
    let mut stream = UnixStream::from(socket);
    stream.set_nonblocking(false)?;
    if !same_user(&stream)? {
        return Err(invalid());
    }
    stream.set_read_timeout(Some(STALL))?;
    stream.set_write_timeout(Some(STALL))?;
    // 先验证宿主再发送参数和正文；正文可能包含令牌。
    let client = Uuid::new_v4();
    stream.write_all(client.as_bytes())?;
    let mut server = [0; 16];
    let mut reply = [0; 32];
    stream.read_exact(&mut server)?;
    stream.read_exact(&mut reply)?;
    verify(&reply, &proof(&key, b'H', client.as_bytes()))?;
    stream.write_all(&proof(&key, b'W', &server))?;
    stream.set_read_timeout(None)?;
    // 认证采用短时限；之后读取助手事件允许等待业务操作自然结束。
    Ok(stream)
}

fn same_user(stream: &UnixStream) -> io::Result<bool> {
    // 窗口处于独立 PID 命名空间，内核可能交付 PID 0；只核对 UID。
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    let status = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len)
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(len as usize == size_of::<libc::ucred>() && cred.uid == rustix::process::geteuid().as_raw())
}

fn proof(key: &Uuid, role: u8, challenge: &[u8; 16]) -> [u8; 32] {
    // 固定长度的双向质询不发送本轮凭据，角色字节阻止复用另一端的应答。
    let mut hash = Sha256::new();
    hash.update(key.as_bytes());
    hash.update([role]);
    hash.update(challenge);
    hash.finalize().into()
}

fn verify(actual: &[u8; 32], expected: &[u8; 32]) -> io::Result<()> {
    if actual.iter().zip(expected).fold(0, |different, (a, b)| different | (a ^ b)) == 0 { Ok(()) } else { Err(invalid()) }
}

pub(crate) fn forward(args: &[OsString]) -> Option<ExitCode> {
    let endpoint = env::var_os(MARKER)?;
    Some(match forward_request(Path::new(&endpoint), args) {
        Ok(status) => {
            if let Some(signal) = status.signal() {
                // 保留 execFile/spawn 对原生助手信号退出的报告。
                unsafe {
                    libc::signal(signal, libc::SIG_DFL);
                    libc::raise(signal);
                }
            }
            ExitCode::from(status.code().unwrap_or(1) as u8)
        }
        Err(_) => {
            // 两侧保持相同的通用错误，避免终端输出能力凭据或受保护参数。
            eprintln!("桌面业务连接不可用或请求无效。");
            ExitCode::FAILURE
        }
    })
}

fn forward_request(endpoint: &Path, args: &[OsString]) -> io::Result<std::process::ExitStatus> {
    let mut request = Request::from_window(args)?;
    let operation = request.validate()?;
    let game_events = request.game_events.then(relay::window_events).transpose()?;
    let mut stream = connect_window(endpoint)?;
    let mut input = Vec::new();
    // 只有明确读 stdin 的操作才等待 EOF；对应 Electron 调用都会关闭写端。
    if operation.max_input != 0 {
        io::stdin().lock().take(operation.max_input as u64 + 1).read_to_end(&mut input)?;
    }
    if input.len() > operation.max_input {
        return Err(invalid());
    }
    request.input = input.len();
    send_request(&mut stream, &request, &input)?;
    relay::receive(stream, game_events, operation.check)
}

fn send_request(stream: &mut UnixStream, request: &Request, input: &[u8]) -> io::Result<()> {
    let header = serde_json::to_vec(request)?;
    if header.len() > request::HEADER_LIMIT {
        return Err(invalid());
    }
    // 头部经过上限检查，写入固定四字节长度不会截断。
    stream.write_all(&(header.len() as u32).to_be_bytes())?;
    stream.write_all(&header)?;
    stream.write_all(input)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "桌面业务请求无效")
}
