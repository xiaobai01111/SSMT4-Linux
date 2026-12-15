//! 会话登记把游戏锁、Prefix 锁与唯一的 systemd scope 关联。

pub(super) mod scope;

use rustix::fs::{FlockOperation, flock};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

const UNAVAILABLE: &str = "无法建立游戏会话：需要可用的 systemd 用户服务和 cgroup v2。";
const CGROUP: &str = "/sys/fs/cgroup";

// 运行目录与用户管理器同寿命，不在数据库中保留跨登录的进程身份。
fn runtime_root() -> io::Result<Option<PathBuf>> {
    let Some(path) = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else { return Ok(None) };
    if !path.is_absolute() {
        return Err(io::Error::other(UNAVAILABLE));
    }
    Ok(Some(path.join("ssmt4-game-sessions")))
}

fn private(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() && meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0 {
        return Ok(());
    }
    Err(io::Error::other(UNAVAILABLE))
}

// 只有 ENOENT 表示登记已经退场；权限或 I/O 错误不能解除运行互斥。
fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn alias(root: &Path, lease: &File) -> io::Result<PathBuf> {
    // Prefix 以目录身份索引，几个游戏用符号链接指向同一目录也会读到相同记录。
    let meta = lease.metadata()?;
    Ok(root.join(format!("{}-{}", meta.dev(), meta.ino())))
}

// 控制命令只接受本地别名的随机代号，不接受路径、通配符或数字 PID。
fn canonical_token(value: &str) -> io::Result<&str> {
    if value.len() == 32 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Ok(value);
    }
    Err(io::Error::other("无效的游戏会话标识。"))
}

struct Location {
    token: String,
    path: PathBuf,
}

impl Location {
    fn new(root: &Path, token: String) -> Self {
        Self { path: root.join(&token), token }
    }

    fn unit(&self) -> String {
        format!("ssmt4-game-{}.scope", self.token)
    }
    // 路径由组内的执行器发布。重新核对末级单位名，不能读取其他 scope 的状态。
    fn events(&self) -> io::Result<Option<PathBuf>> {
        let Some(group) = optional(fs::read_to_string(self.path.join("cgroup")))? else { return Ok(None) };
        let relative = Path::new(&group).strip_prefix("/").map_err(io::Error::other)?;
        if !relative.components().all(|part| matches!(part, Component::Normal(_)))
            || relative.file_name().and_then(|name| name.to_str()) != Some(self.unit().as_str())
        {
            return Err(io::Error::other("游戏会话隔离组身份异常。"));
        }
        Ok(Some(Path::new(CGROUP).join(relative).join("cgroup.events")))
    }

    fn populated(&self) -> io::Result<bool> {
        populated(self.events()?.as_deref())
    }

    fn phase(&self) -> io::Result<&'static str> {
        let events = self.events()?;
        if populated(events.as_deref())? {
            return if locked(&self.path.join("stopping"))? { Ok("stopping") } else { Ok("running") };
        }
        // 其他启动仍要等前后置步骤和临时运行库回收，不能把空组直接视为空闲。
        match (locked(&self.path.join("owner"))?, events.is_some()) {
            (false, _) => Ok("idle"),
            (true, true) => Ok("finishing"),
            (true, false) => Ok("starting"),
        }
    }
}

// populated 计算全部子 cgroup，不依赖 systemd 单元是否仍留在活动列表中。
fn populated(path: Option<&Path>) -> io::Result<bool> {
    let Some(path) = path else { return Ok(false) };
    match fs::read_to_string(path) {
        Ok(events) => parse_population(&events),
        // 组可能在 open 和 read 之间被回收，内核此时返回 ENODEV 而不是 ENOENT。
        Err(error) if error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ENODEV) => Ok(false),
        Err(error) => Err(error),
    }
}

// 即使组仍然可读，缺少人口字段也不能作为排空证据。
fn parse_population(events: &str) -> io::Result<bool> {
    match events.lines().find(|line| line.starts_with("populated ")) {
        Some("populated 1") => Ok(true),
        Some("populated 0") => Ok(false),
        _ => Err(io::Error::other("无法确认游戏会话的进程状态。")),
    }
}

// 锁与组状态独立：启动主管失联后仍可查组；停止请求失联后仍可重试。
// 文件不存在与文件存在但无锁都代表没有正在执行的对应助手。
fn locked(path: &Path) -> io::Result<bool> {
    let Some(file) = optional(File::open(path))? else { return Ok(false) };
    match flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(false),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn locate(lease: &File) -> io::Result<Option<Location>> {
    let Some(root) = runtime_root()? else { return Ok(None) };
    if optional(private(&root))?.is_none() {
        return Ok(None);
    }
    let Some(token) = optional(fs::read_to_string(alias(&root, lease)?))? else { return Ok(None) };
    canonical_token(&token)?;
    Ok(Some(Location::new(&root, token)))
}

pub(in crate::server) fn check_idle(lease: &File) -> io::Result<()> {
    if let Some(location) = locate(lease)?
        && location.phase()? != "idle"
    {
        return Err(crate::server::game_install::guard::busy());
    }
    Ok(())
}

// 读取只观察已发布的记录，不需要获取游戏锁，也不会导致正在运行的助手阻塞。
pub(super) fn status(lease: Option<File>) -> io::Result<Value> {
    if let Some(lease) = lease
        && let Some(location) = locate(&lease)?
    {
        let phase = location.phase()?;
        if phase != "idle" {
            return Ok(json!({"phase": phase, "token": location.token}));
        }
    }
    Ok(json!({"phase": "idle"}))
}

// 停止锁只串行同一令牌，不等待正在持有游戏锁的启动助手。
fn submit_stop(location: &Location) -> io::Result<()> {
    let marker = location.path.join("stopping");
    let request = File::options().write(true).create(true).truncate(false).mode(0o600).open(&marker)?;
    // 停止助手若在发出请求前退出，内核释放此锁；旧标记不会永久挡住重试。
    match flock(&request, FlockOperation::NonBlockingLockExclusive) {
        Err(rustix::io::Errno::WOULDBLOCK) => return Ok(()),
        result => result?,
    }
    // systemd 先发 TERM；宽限期满后清理整个 scope，不向名称或数字 PID 发信号。
    let stopped = Command::new("systemctl")
        .args(["--user", "--no-ask-password", "stop", "--", &location.unit()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    // 以组内进程是否排空为准，不能只凭 systemctl 的回执判断停止完成。
    if !location.populated()? {
        return Ok(());
    }
    optional(fs::remove_file(marker))?;
    stopped?;
    Err(io::Error::other("无法终止游戏会话，隔离组内仍有进程。"))
}

// 每次重新核对页面给出的令牌；切换游戏或旧窗口迟到的点击都不能命中新单位。
pub(super) fn stop(lease: Option<File>, token: &str) -> io::Result<Value> {
    canonical_token(token)?;
    let location = lease
        .as_ref()
        .map(locate)
        .transpose()?
        .flatten()
        .filter(|location| location.token == token)
        .ok_or_else(|| io::Error::other("该游戏会话已结束，请刷新状态。"))?;
    if !location.populated()? {
        return Err(io::Error::other("该游戏会话已结束或尚未启动。"));
    }
    submit_stop(&location)?;
    Ok(json!({"completed": true}))
}

pub(super) struct Session {
    location: Location,
    owner: File,
    aliases: Vec<PathBuf>,
}

// 初始记录必须一次发布；并行查询不能读到半个代号。
fn register(path: &Path, token: &str) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().expect("索引位于用户运行目录"))?;
    file.write_all(token.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

fn create_private(path: &Path, reuse: bool) -> io::Result<()> {
    let created = fs::DirBuilder::new().mode(0o700).create(path);
    match created {
        Err(error) if reuse && error.kind() == io::ErrorKind::AlreadyExists => private(path),
        result => result,
    }
}

fn initialize_root() -> io::Result<PathBuf> {
    let root = runtime_root()?.ok_or_else(|| io::Error::other(UNAVAILABLE))?;
    private(root.parent().expect("会话目录位于用户运行目录"))?;
    fs::metadata(Path::new(CGROUP).join("cgroup.controllers")).map_err(|_| io::Error::other(UNAVAILABLE))?;
    // 已存在的目录也必须校验所有者，不能借用符号链接或其他用户的登记。
    create_private(&root, true)?;
    Ok(root)
}

impl Session {
    pub(super) fn begin<'a>(leases: impl IntoIterator<Item = &'a File>) -> io::Result<Self> {
        let root = initialize_root()?;
        let token = Uuid::new_v4().simple().to_string();
        let location = Location::new(&root, token);
        create_private(&location.path, false)?;
        // 发布别名前已占用所有权；准备中同样阻止其他进程接管游戏或 Prefix。
        let owner_path = location.path.join("owner");
        let owner = File::options().create_new(true).write(true).mode(0o600).open(owner_path)?;
        flock(&owner, FlockOperation::LockExclusive)?;
        let mut session = Self { location, owner, aliases: Vec::new() };
        for lease in leases {
            let key = alias(&root, lease)?;
            register(&key, &session.location.token)?;
            session.aliases.push(key);
        }
        Ok(session)
    }

    pub(super) fn stopped(&self) -> bool {
        self.location.path.join("stopping").is_file()
    }

    // 原始日志沿用正在运行的会话代号，不生成另一套身份。
    pub(super) fn token(&self) -> &str {
        &self.location.token
    }

    pub(super) fn worker(&self, command: &mut Command) {
        command.arg(&self.location.path);
        command.env("SSMT4_GAME_OWNER_FD", self.owner.as_raw_fd().to_string());
        // 仅执行器继承这份所有权；Rust 意外退出后，后置脚本仍占用两个登记。
        let fd = self.owner.as_raw_fd();
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 执行器异常退出时保留登记；存活的组仍可终止，且不能被另一次启动覆盖。
        if !matches!(self.location.populated(), Ok(false)) {
            return;
        }
        // 正常返回时调用方仍持有游戏与 Prefix 锁，新启动不可能先覆盖别名。
        for key in &self.aliases {
            cleanup(fs::remove_file(key));
        }
        cleanup(fs::remove_dir_all(&self.location.path));
    }
}

fn cleanup(result: io::Result<()>) {
    if let Err(error) = result
        && error.kind() != io::ErrorKind::NotFound
    {
        // 文件留在运行目录也不会变成活会话；不把清理登记失败当成游戏失败。
        log::warn!("清理游戏会话登记失败：{}", error.kind());
    }
}
