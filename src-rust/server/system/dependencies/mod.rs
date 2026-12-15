//! 只检查调用者明确指定的目标。程序参数逐项传给操作系统，库的构造和析构都在子进程内完成。

mod electron;
mod evidence;
mod packages;
mod snapshot;
pub use electron::system_electron;
pub use snapshot::ui_system_dependencies;

use super::{Dependency, Detection};
use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
use rustix::{
    fs::{Access, AtFlags, CWD, accessat},
    process::{Pid, Signal, kill_process_group},
};
use std::{
    env,
    error::Error,
    ffi::OsStr,
    fs, io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const LIBRARY_FLAG: &str = "--ssmt4-probe-library";
// 成功码须由助手显式返回，库构造函数提前以常规状态 0 退出不代表完成了装载。
const LOADED: u8 = 20;
const MISSING: u8 = 10;
const DENIED: u8 = 11;
const LOAD_FAILED: u8 = 12;

/// 运行库可以是 soname 或路径，动态链接器按本机架构和搜索规则解析它的所有依赖。
fn probe_library(path: &Path) -> u8 {
    // SAFETY: 接口仅接受调用方明确指定的可信库。加载、重定位和析构均在一次性助手中隔离。
    let loaded = unsafe { Library::open(Some(path), RTLD_NOW | RTLD_LOCAL) };
    match loaded {
        Ok(library) => library.close().map_or(LOAD_FAILED, |()| LOADED),
        // libloading 将 dlerror 的系统诊断保存在来源字段，外层显示文字仅说明调用失败。
        Err(error) => error.source().map_or(LOAD_FAILED, |cause| library_failure(path, &cause.to_string())),
    }
}

/// 助手使用 C locale。仅目标本身缺失才报告 missing，缺少传递依赖属于装载失败。
fn library_failure(path: &Path, message: &str) -> u8 {
    if message.contains("Permission denied") {
        return DENIED;
    }
    // glibc 和 musl 的错误前缀不同，完整比对 soname，避免误认缺失的传递依赖。
    let message = message.strip_prefix("Error loading shared library ").unwrap_or(message);
    let name = path.to_string_lossy();
    if message.strip_prefix(name.as_ref()).is_some_and(|rest| rest.starts_with(':') && rest.contains("No such file or directory")) {
        MISSING
    } else {
        LOAD_FAILED
    }
}

/// 单独的入口只接收一个库名。探测助手不会进入正常 App 启动流程。
pub(super) fn library_probe_exit() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref()? != OsStr::new(LIBRARY_FLAG) {
        return None;
    }
    let status = match (args.next(), args.next()) {
        (Some(path), None) if !path.is_empty() => probe_library(Path::new(&path)),
        _ => LOAD_FAILED,
    };
    Some(ExitCode::from(status))
}

/// 内核按有效身份、ACL 和挂载权限检查执行权，不靠权限位猜测。
pub(super) fn check_executable(path: &Path) -> io::Result<()> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "目标不是普通文件"));
    }
    accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).map_err(io::Error::from)
}

fn executable(path: &Path) -> io::Result<PathBuf> {
    check_executable(path)?;
    std::path::absolute(path)
}

/// 含路径的目标只检查指定位置，裸程序名才采用 PATH 搜索。
fn resolve(program: &Path, search: Option<&OsStr>) -> io::Result<PathBuf> {
    if program.as_os_str().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "程序名为空"));
    }
    if program.parent() != Some(Path::new("")) {
        return executable(program);
    }
    let search = search.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "PATH 未设置"))?;
    search_path(program, env::split_paths(search))
}

/// 优先返回首个实际可执行的匹配项，所有候选都缺失时保留 NotFound。
fn search_path(program: &Path, dirs: impl Iterator<Item = PathBuf>) -> io::Result<PathBuf> {
    use io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};

    let mut reason = None;
    // 跳过找不到的候选；权限错误不应遮住其他原因，也不能阻止继续搜索。
    for dir in dirs {
        let result = executable(&dir.join(program));
        let Err(error) = result else {
            return result;
        };
        match error.kind() {
            NotFound | NotADirectory => {}
            PermissionDenied => {
                reason.get_or_insert(error);
            }
            _ => reason = Some(error),
        }
    }
    Err(reason.unwrap_or_else(|| io::Error::new(NotFound, "PATH 中未找到程序")))
}

pub(crate) fn getent_path() -> io::Result<&'static Path> {
    first_regular_file(["/usr/bin/getent", "/bin/getent", "/run/current-system/sw/bin/getent"].map(Path::new))
}

fn first_regular_file<'a>(paths: impl IntoIterator<Item = &'a Path>) -> io::Result<&'a Path> {
    let mut failure = io::ErrorKind::NotFound.into();
    for path in paths {
        match regular_file(path) {
            Ok(true) => return Ok(path),
            Ok(false) => {}
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

/// 找不到常规文件是确定的结果，其他元数据错误须保留给调用者。
fn regular_file(path: &Path) -> io::Result<bool> {
    use io::ErrorKind::{NotADirectory, NotFound};

    match fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(false),
        Err(e) => Err(e),
    }
}

/// 未回收的子进程仍占用 PID，清理进程组之后再等待，可避免给复用该 PID 的进程发送信号。
fn terminate(child: &mut Child) -> io::Result<()> {
    // 命令在独立进程组中运行，普通子进程也会收到相同的终止信号。
    let group = kill_process_group(Pid::from_child(child), Signal::KILL);
    let leader = child.kill();
    let waited = child.wait();
    // 退出与信号可能竞赛。ESRCH 表示目标已经消失，wait 仍然必须执行。
    match (group, leader) {
        (Err(e), _) if e != rustix::io::Errno::SRCH => Err(e.into()),
        (_, Err(e)) if e.kind() != io::ErrorKind::InvalidInput && e.raw_os_error() != Some(rustix::io::Errno::SRCH.raw_os_error()) => {
            Err(e)
        }
        _ => waited.map(drop),
    }
}

/// 每次检查退出状态后按剩余时间休眠，短超时不会被固定轮询周期延长。
fn wait_until(child: &mut Child, timeout: Duration) -> io::Result<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "依赖探测超时"));
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

/// 输出只写入调用者提供的文件或 /dev/null；不会因管道填满或后代持有写端而阻塞。
pub(in crate::server) fn run_command(command: &mut Command, stdout: Stdio, timeout: Duration) -> io::Result<ExitStatus> {
    run_probe(command.stdout(stdout).stderr(Stdio::null()), timeout)
}

/// 复用命令构造器配置输出，探测器负责等待和回收，不接触输出内容。
fn run_probe(command: &mut Command, timeout: Duration) -> io::Result<ExitStatus> {
    // 没有有效的等待预算就不启动进程，防止调用方得到无法回收的任务。
    if timeout.is_zero() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "超时必须大于零"));
    }
    let mut child = command.process_group(0).stdin(Stdio::null()).spawn()?;
    wait_until(&mut child, timeout).map_err(|cause| match terminate(&mut child) {
        Ok(()) => cause,
        Err(e) => io::Error::new(cause.kind(), format!("{cause}，清理子进程也失败: {e}")),
    })
}

fn program_check(program: &Path, args: Option<&[&str]>, timeout: Duration) -> Detection<()> {
    // 解析出的绝对路径直接用于启动，避免二次 PATH 搜索选中另一个程序。
    let path = match resolve(program, env::var_os("PATH").as_deref()) {
        Ok(path) => path,
        Err(e) => return resolution_failure(program, e),
    };
    // None 只检查可执行性。Some 即使没有参数也明确要求启动该程序。
    let Some(args) = args else {
        return Detection::Detected(());
    };
    match run_command(Command::new(&path).args(args), Stdio::null(), timeout) {
        Ok(status) if status.success() => Detection::Detected(()),
        Ok(status) => Detection::Unavailable(format!("{} 探测返回 {status}", path.display())),
        Err(e) => Detection::Error(format!("{} 无法完成执行: {e}", path.display())),
    }
}

/// 权限不足能确认当前身份无法使用目标，未设置搜索路径则缺少判断依据。
fn resolution_failure(path: &Path, e: io::Error) -> Detection<()> {
    let reason = format!("{}: {e}", path.display());
    match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => Detection::Unavailable(reason),
        io::ErrorKind::Unsupported => Detection::Unknown(reason),
        _ => Detection::Error(reason),
    }
}

fn library_check(library: &Path, helper: &Path, timeout: Duration) -> Detection<()> {
    if library.as_os_str().is_empty() {
        return Detection::Error("运行库名为空".into());
    }
    // 助手的退出码专用于库探测，程序探测不会按这套状态码解释。
    match run_command(Command::new(helper).arg(LIBRARY_FLAG).arg(library).env("LC_ALL", "C"), Stdio::null(), timeout) {
        Ok(status) => library_outcome(library, status),
        Err(e) => Detection::Error(format!("探测 {} 失败: {e}", library.display())),
    }
}

/// 助手正常退出时返回一个字节。因信号退出时保留原始状态，便于区分崩溃和装载失败。
fn library_outcome(library: &Path, status: ExitStatus) -> Detection<()> {
    let label = library.display();
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    match code {
        Some(LOADED) => Detection::Detected(()),
        Some(MISSING) => Detection::Unavailable(format!("动态链接器找不到 {label}")),
        Some(DENIED) => Detection::Unavailable(format!("无权装载 {label}")),
        _ => Detection::Error(format!("无法装载 {label}，探测进程 {status}")),
    }
}

/// 获取助手路径失败仅影响运行库，程序探测仍按序执行。
pub(super) fn check(targets: &[Dependency<'_>], timeout: Duration) -> Vec<Detection<()>> {
    targets
        .iter()
        .map(|target| match target {
            Dependency::Program { program, arguments } => program_check(program, *arguments, timeout),
            Dependency::Library(path) => isolated_library(path, timeout),
        })
        .collect()
}

/// 在当前可执行文件的全新实例中调用动态链接器，库构造函数失败不会终止调用者。
fn isolated_library(path: &Path, timeout: Duration) -> Detection<()> {
    match env::current_exe() {
        Ok(helper) => library_check(path, &helper, timeout),
        Err(e) => Detection::Error(format!("无法定位运行库检测助手: {e}")),
    }
}

#[cfg(test)]
mod tests;
