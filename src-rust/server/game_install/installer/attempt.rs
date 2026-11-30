//! 锁和退出回执分工：锁证明仍可能有写者，回执才说明哪一次已确认执行以何种状态退出。

use super::{bad, hex, media::identity};
use crate::server::{filesystem::descriptor, task_cache};
use rustix::fs::{FlockOperation, Mode, OFlags, ResolveFlags, flock, openat, openat2};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
};

const LOCK: &str = "installer.lock";
const ATTEMPT: &str = "installer-attempt.json";
const EXIT: &str = "installer-exit.json";

// token 区分这个确认尝试，sha 将它限制到该次下载的不可变计划。
#[derive(Serialize, Deserialize)]
pub(super) struct Attempt {
    pub token: String,
    pub sha: String,
    pub runtime: String,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    token: String,
    sha: String,
    result: Result<i32, String>,
    // 老版本的退出回执未记录日志设备状态，仍按已有任务结果结算。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log_warning: Option<String>,
}

// 信号退出与无法 exec 通过错误报告，不能伪造为普通退出码。
pub(crate) enum Observation {
    Running,
    Exited(i32),
}

fn existing(task: &File) -> io::Result<File> {
    // 检查前只取 O_PATH，避免替换成 FIFO 后以普通方式打开时阻塞。
    let resolve = ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH;
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pin = File::from(openat2(task, LOCK, flags, Mode::empty(), resolve)?);
    let m = pin.metadata()?;
    // 锁永不按名称删除；异常硬链接、公共权限或替换成设备都不能提供执行凭据。
    if !m.is_file() || m.nlink() != 1 || m.mode() & 0o077 != 0 || m.uid() != rustix::process::geteuid().as_raw() {
        return Err(bad("安装器专属锁身份异常"));
    }
    let opened = File::open(descriptor(&pin))?;
    Ok(opened)
}

pub(super) fn create_lock(task: &File) -> io::Result<()> {
    let create = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mode = Mode::RUSR | Mode::WUSR;
    // 恢复准备可以重开锁，但绝不替换其 inode；因此正在运行者不会失去独占性。
    match openat(task, LOCK, create, mode) {
        Ok(_) => task.sync_all(),
        Err(rustix::io::Errno::EXIST) => existing(task).map(drop),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn lock(task: &File) -> io::Result<File> {
    let file = existing(task)?;
    // 不等待写者；正在执行的向导应继续运行，由观察者返回进行中。
    flock(&file, FlockOperation::NonBlockingLockExclusive)?;
    Ok(file)
}

pub(super) fn inherited(task: &File) -> io::Result<File> {
    use std::os::fd::AsFd;
    // dup 的文件描述与宿主是同一个 flock 所有者；另行 open 同一 inode 必须仍会争锁。
    let lease = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    if identity(&lease)? != identity(&existing(task)?)? {
        return Err(bad("监督助手未继承专属执行锁"));
    }
    match lock(task) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => flock(&lease, FlockOperation::NonBlockingLockExclusive)?,
        _ => return Err(bad("安装器执行锁已失效")),
    }
    Ok(lease)
}

impl Attempt {
    pub fn fresh(task: &File, sha: &str, key: &str) -> io::Result<Self> {
        if task_cache::load::<Self>(task, ATTEMPT.as_ref())?.is_some() {
            return Err(bad("本任务已有向导尝试，禁止重复启动"));
        }
        let mut nonce = [0u8; 16];
        // 使用内核随机数而不是进程号或时钟，避免宿主崩溃后重用某个尝试身份。
        let mut random = File::open("/dev/urandom")?;
        random.read_exact(&mut nonce)?;
        Ok(Self { token: hex(nonce), sha: sha.into(), runtime: key.into() })
    }

    pub fn save(&self, task: &File) -> io::Result<()> {
        task_cache::save(task, ATTEMPT.as_ref(), self)
    }

    pub fn required(task: &File, token: &str) -> io::Result<Self> {
        // 监督命令只给出 token，固定计划和运行时仍取自父任务保存的授权。
        let item: Self = task_cache::load(task, ATTEMPT.as_ref())?.ok_or_else(|| bad("安装器中断，未登记"))?;
        if item.token != token {
            return Err(bad("监督尝试与父任务不符"));
        }
        Ok(item)
    }

    // 第三方错误消息只作文本，退出码的类型始终独立于显示内容。
    pub fn finish(&self, task: &File, (result, log_warning): (io::Result<i32>, Option<String>)) -> io::Result<()> {
        let exit = Receipt { log_warning, token: self.token.clone(), sha: self.sha.clone(), result: result.map_err(|e| e.to_string()) };
        task_cache::save(task, OsStr::new(EXIT), &exit)
    }
}

pub(super) fn consume(task: &File, token: &str) -> io::Result<()> {
    // 即使有人将已经结束的同一个助手命令重放，也无法二次取得此独占标记。
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
    let mut file = File::from(openat(task, "installer-started", flags, Mode::RUSR | Mode::WUSR)?);
    // 旧版空标记无法证明未被替换。新标记保留本次确认令牌，供成功后逐项核对。
    io::Write::write_all(&mut file, token.as_bytes())?;
    // 执行前同步标记和目录；崩溃恢复不会把未退出的尝试当成尚未开始。
    file.sync_all()?;
    task.sync_all()
}

pub(super) fn result(task: &File, (id, sha): super::Job<'_>, token: &str) -> io::Result<Observation> {
    let _guard = match lock(task) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(Observation::Running),
        result => result?,
    };
    // 必须在确认写者排空之后读取同步回执；没有回执永远不以同名产物替代。
    let attempt = Attempt::required(task, token)?;
    let receipt: Receipt = task_cache::load(task, EXIT.as_ref())?.ok_or_else(|| bad("安装器中断，未登记"))?;
    if attempt.sha != sha || receipt.sha != sha || receipt.token != token {
        return Err(bad("退出回执与本次向导身份不符"));
    }
    receipt.observation(id)
}

impl Receipt {
    // 向导可能早于当前桌面会话退出，由观察到匹配回执的一侧记录设备状态。
    fn observation(self, id: i64) -> io::Result<Observation> {
        if let Some(warning) = self.log_warning {
            crate::logging::business::container_output_failed(id, &warning);
        }
        self.result.map(Observation::Exited).map_err(io::Error::other)
    }
}

// 父记录提供尝试令牌，成功退出回执才允许认领这一尝试生成的临时文件。
pub(in crate::server::game_install) fn retire_attempt(
    task: &File,
    (sha, token): (&str, &str),
    mut visit: impl FnMut(&str, &File) -> io::Result<()>,
) -> io::Result<()> {
    use super::super::retire::candidate;
    let attempt = inspect(task, ATTEMPT, |r: Attempt| (r.sha.as_str(), r.token.as_str()) == (sha, token));
    let exit = inspect(task, EXIT, |r: Receipt| (r.sha.as_str(), r.token.as_str()) == (sha, token) && r.result == Ok(0));
    for (name, proof) in [(ATTEMPT, attempt), (EXIT, exit), ("installer-started", started(task, token))] {
        if let Some(file) = candidate(proof)?.flatten() {
            visit(name, &file)?;
        }
    }
    Ok(())
}

// 文件身份和解码来自同一次安全打开；不把随后换到原名的文件交给清单。
fn inspect<T: serde::de::DeserializeOwned>(task: &File, name: &str, agrees: impl FnOnce(T) -> bool) -> io::Result<Option<File>> {
    let Some(file) = task_cache::open_record(task, name.as_ref())? else { return Ok(None) };
    Ok(agrees(serde_json::from_reader(&file)?).then_some(file))
}

fn started(task: &File, token: &str) -> io::Result<Option<File>> {
    let Some(mut file) = task_cache::open_record(task, "installer-started".as_ref())? else { return Ok(None) };
    if file.metadata()?.len() != 32 {
        return Ok(None);
    }
    let mut raw = [0; 32];
    file.read_exact(&mut raw)?;
    Ok((raw.as_slice() == token.as_bytes()).then_some(file))
}
