//! 冻结一轮桌面的运行声明，预检在单独上下文装载候选。
use super::{Candidate, Distribution, State, Verified, check_digest, invalid, open_store, sha256};
use crate::server::filesystem::runtime::{LIMIT, Snapshot, decode_declaration, open_existing, read_bytes, read_path, resource_root};
use serde::de::DeserializeOwned;
use std::{
    cell::RefCell,
    io,
    sync::{Arc, OnceLock, RwLock},
};

pub const SELECTION_ENV: &str = "SSMT4_RUNTIME_SELECTION";
pub const LEGACY_SELECTION_ENV: &str = "SSMT4_RUNTIME_REVISION";
const INDEX: &str = "sources.toml";

fn local_snapshot() -> io::Result<Snapshot> {
    // 固定目录句柄以免一个会话混用两棵文件树。
    let dir = open_existing(&resource_root()?)?;
    let index = decode_declaration(&read_bytes(&dir, INDEX, LIMIT)?)?;
    Snapshot::load(index, |path| read_path(&dir, path, LIMIT))
}

impl Snapshot {
    fn identity(&self) -> io::Result<String> {
        Ok(sha256(&serde_json::to_vec(self)?))
    }
}

// 进程启动只看本机选择。即使显示版本与随包一致，也可能存在已验证的同版修订。
fn stored() -> io::Result<Option<Verified>> {
    if crate::server::development::storage_resources()?.is_some() {
        return Ok(None);
    }
    // 支持交付的安装包可完全在本地读取保存的快照，网络来源不参与选择。
    let host = Distribution::load()?;
    State::selection(&host).map(|(_, snapshot)| snapshot).map_err(|error| {
        io::Error::new(error.kind(), format!("活动 Runtime 快照不可用，可运行 resource-update runtime-rollback 恢复：{error}"))
    })
}

// 旧版 JSON 指针只用于诊断，中央选择建立后继续保留其原件。
pub fn legacy_warning() -> io::Result<Option<&'static str>> {
    if crate::server::development::storage_resources()?.is_some() {
        return Ok(None);
    }
    if let Some(directory) = open_store(false)?
        && State::load(&directory)?.is_some()
    {
        return Ok(None);
    }
    let legacy = super::super::snapshot::legacy_marker()?;
    Ok(legacy.then_some("发现旧版 Runtime 缓存。当前使用随包声明，请重新检查资源更新或恢复。"))
}

// 发布预检在独立助手内使用本线程的候选。现有业务读取入口仍按模块名载入同一批声明。
thread_local! {
    static CHECKING: RefCell<Option<Arc<Snapshot>>> = const { RefCell::new(None) };
}

pub(super) fn checking_candidate() -> bool {
    CHECKING.with_borrow(Option::is_some)
}

pub(in crate::server::filesystem::runtime) fn candidate_value<T: DeserializeOwned>(key: &str) -> io::Result<Option<T>> {
    CHECKING.with_borrow(|checking| checking.as_ref().map(|snapshot| snapshot.value(key)).transpose())
}

fn with_snapshot<T>(snapshot: &Arc<Snapshot>, operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    if checking_candidate() {
        return Err(invalid("运行声明校验不能嵌套"));
    }
    struct EndCheck;
    impl Drop for EndCheck {
        fn drop(&mut self) {
            // 即使校验器异常退出，后续请求也不读取临时快照。
            CHECKING.with_borrow_mut(|checking| *checking = None);
        }
    }
    // 校验和桌面投影中的派生字段均通过原业务模块入口读取固定声明。
    CHECKING.with_borrow_mut(|checking| *checking = Some(Arc::clone(snapshot)));
    let _guard = EndCheck;
    operation()
}

impl Verified {
    pub(crate) fn validate(&self, checks: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        with_snapshot(&self.snapshot, checks)
    }
}

// Desktop 先冻结本轮声明；业务助手和 Electron 只收到固定身份，不接受渲染器提供的路径。
// 同一宿主的业务缓存活到进程退出，窗口重建也沿用本次启动的运行声明。
static PROCESS_SNAPSHOT: OnceLock<(String, Arc<Snapshot>)> = OnceLock::new();
// 同一份内存声明由读锁交给并行下载工作器。
static SESSION: RwLock<Option<(String, Arc<Snapshot>)>> = RwLock::new(None);

pub struct Session {
    selection: String,
}

impl Session {
    pub fn begin() -> io::Result<Self> {
        // 进程重建窗口会复用启动缓存。独立重启宿主才选择新版本。
        let (selection, snapshot) = process_selection()?;
        *SESSION.write().map_err(|_| invalid("无法冻结桌面运行声明"))? = Some((selection.clone(), snapshot));
        Ok(Self { selection })
    }

    pub fn selection(&self) -> &str {
        &self.selection
    }
}

fn process_selection() -> io::Result<(String, Arc<Snapshot>)> {
    if let Some(active) = PROCESS_SNAPSHOT.get() {
        return Ok(active.clone());
    }
    let active = if let Some(release) = stored()? {
        (format!("release:{}", release.digest), release.snapshot)
    } else {
        let snapshot = local_snapshot()?;
        (format!("bundled:{}", snapshot.identity()?), Arc::new(snapshot))
    };
    Ok(PROCESS_SNAPSHOT.get_or_init(|| active).clone())
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(mut session) = SESSION.write() {
            *session = None;
        }
    }
}

pub(in crate::server::filesystem::runtime) fn session() -> io::Result<Option<Arc<Snapshot>>> {
    let active = SESSION.read().map_err(|_| invalid("无法读取桌面运行声明"))?;
    Ok(active.as_ref().map(|(_, snapshot)| Arc::clone(snapshot)))
}

// 独立原生工作器也固定进程选取，后续派生子进程只接收已核验身份。
type Selection = (String, Arc<Snapshot>);

pub(crate) fn pass_selection(command: &mut std::process::Command) -> io::Result<()> {
    let active = SESSION.read().map_err(|_| invalid("无法读取桌面运行声明"))?;
    let selection = active.as_ref().map(|value| value.0.as_str()).map_or_else(|| native_selection().map(|value| value.0.as_str()), Ok)?;
    command.env_remove(LEGACY_SELECTION_ENV).env(SELECTION_ENV, selection);
    Ok(())
}

pub(in crate::server::filesystem::runtime) fn selected() -> io::Result<Arc<Snapshot>> {
    Ok(Arc::clone(&native_selection()?.1))
}

// 独立助手和后台工作器都在首次访问后复用本进程的选择。
fn native_selection() -> io::Result<&'static Selection> {
    static NATIVE: OnceLock<Selection> = OnceLock::new();
    if let Some(selection) = NATIVE.get() {
        return Ok(selection);
    }
    let choice = own_selection()?;
    Ok(NATIVE.get_or_init(|| choice))
}

fn own_selection() -> io::Result<Selection> {
    if let Some(value) = std::env::var_os(SELECTION_ENV) {
        let pin = value.into_string().map_err(|_| invalid("桌面 Runtime 快照身份无效"))?;
        let snapshot = pinned_snapshot(&pin)?;
        return Ok((pin, snapshot));
    }
    if std::env::var_os(LEGACY_SELECTION_ENV).is_some() {
        return Err(invalid("旧版 Runtime 会话无法验证，请重新打开桌面"));
    }
    process_selection()
}

fn pinned_snapshot(pin: &str) -> io::Result<Arc<Snapshot>> {
    if let Some(digest) = pin.strip_prefix("bundled:") {
        check_digest(digest)?;
        return pinned_local(digest);
    }
    let digest = release_pin(pin).ok_or_else(|| invalid("桌面 Runtime 快照与当前会话不匹配"))?;
    pinned_release(digest)
}

pub(super) fn release_pin(pin: &str) -> Option<&str> {
    // 旧窗口已持有的快照摘要仍然受同一交付校验，可继续使用。
    pin.strip_prefix("release:").or_else(|| pin.strip_prefix("signed:"))
}

fn pinned_local(digest: &str) -> io::Result<Arc<Snapshot>> {
    // 信任随包目录或显式选定的工作树，但保证身份与宿主握手一致。
    let snapshot = local_snapshot()?;
    if snapshot.identity()? != digest {
        return Err(invalid("本轮桌面的 Runtime 工作树或随包内容已变化，请重启桌面"));
    }
    Ok(Arc::new(snapshot))
}

fn pinned_release(digest: &str) -> io::Result<Arc<Snapshot>> {
    if crate::server::development::storage_resources()?.is_some() {
        return Err(invalid("开发 Runtime 仅使用已选的工作树"));
    }
    // 环境变量只指定摘要，磁盘记录仍需核对交付内容及主程序兼容性。
    let host = Distribution::load()?;
    let dir = open_store(false)?.ok_or_else(|| invalid("本轮桌面的 Runtime 快照目录缺失"))?;
    let release = Candidate::read(&dir, digest, &host)?;
    Ok(release.snapshot)
}

// Electron 只接收已声明的窗口字段，候选正文与发布元数据留在宿主。
pub fn export(args: &[std::ffi::OsString], out: impl io::Write) -> io::Result<()> {
    if !args.is_empty() {
        return Err(invalid("运行声明快照不接收参数"));
    }
    let snapshot = session()?.map(Ok).unwrap_or_else(selected)?;
    let projection = with_snapshot(&snapshot, || snapshot.desktop_projection())?;
    Ok(serde_json::to_writer(out, &projection)?)
}
