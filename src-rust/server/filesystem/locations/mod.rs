//! 启动索引独立于可迁移的数据。活动布局只在所有目标成功发布后切换。
//! 先按运行环境找到默认根，再从其中的索引读取活动位置；不能反过来从活动位置找索引。
//! 索引与会话锁不会随主数据复制，否则两个进程可能各自持有一把有效的锁。

mod archive;
mod binding;
mod control;
mod copy;
mod development;
mod directory;
mod layout;
mod recovery;
mod stage;
mod target;
mod transfer;

use super::{Root, user_dir};
use crate::UiIssue;
use crate::server::StartupResources;
use control::Control;
pub(crate) use copy::backup_sqlite_snapshot;
use development::check_layouts as check_development_layouts;
#[cfg(ssmt4_database_dev)]
pub(crate) use development::with_development_database;
pub(crate) use directory::existing as open_control;
pub(crate) use recovery::{capture_active, check_recovery, restore_active, witness_active};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
};

// 只有默认根的这个直接子目录是控制目录，不按目录名排除自定义卷上的业务数据。
pub(crate) const INDEX: &str = "locations";
// 此名保留给升级入口；即使旧目录已迁走，也不能把它选作新的业务目录。
const LEGACY_INDEX: &str = ".ssmt4-linux-locations";
const FILE: &str = "locations.json";
const METADATA: &str = "Metadata";

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Choices {
    data: Option<PathBuf>,
    config: Option<PathBuf>,
    // 旧索引字段仅用于反序列化；不重定位原件，不再保存可变日志位置。
    #[serde(rename = "logs", skip_serializing)]
    _logs: Option<PathBuf>,
    #[serde(rename = "platform_logs", skip_serializing)]
    _platform_logs: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Serialize)]
pub(crate) struct Paths {
    pub(crate) data: PathBuf,
    pub(crate) config: PathBuf,
    pub(crate) logs: PathBuf,
}

impl Choices {
    // 旧版日志选择不参与当前布局的恢复点。
    fn same_overrides(&self, other: &Self) -> bool {
        self.data == other.data && self.config == other.config
    }

    // 显式选择的配置位置保持独立；日志不随主数据目录迁移。
    fn resolve(&self, home: &Path) -> Paths {
        let data = self.data.clone().unwrap_or_else(|| home.join(user_dir::DATA));
        Paths { config: self.config.clone().unwrap_or_else(|| data.join("config")), logs: user_dir::logs_path(home), data }
    }

    // 只允许迁移主目录与配置目录。
    fn field(&mut self, key: &str) -> io::Result<&mut Option<PathBuf>> {
        match key {
            "data" => Ok(&mut self.data),
            "config" => Ok(&mut self.config),
            _ => Err(io::Error::other("未知存储目录")),
        }
    }
}

type PlannedParent = (PathBuf, u64, u64);

#[derive(Clone, Deserialize, Serialize)]
/// 在复制任何数据前持久化请求，以便启动期间中断后继续。
struct Plan {
    id: String,
    next: Choices,
    // 只比较挂载路径不能识别换盘；发布父目录还必须匹配设备号与 inode。
    parents: Vec<PlannedParent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    targets: Option<Vec<target::PlannedTarget>>,
}

#[derive(Default, Deserialize, Serialize)]
/// 最近一次失败随索引保留，下一次仍可用旧布局打开桌面进行修正。
struct State {
    active: Choices,
    pending: Option<Plan>,
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_code: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    error_params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    roots: Option<binding::Roots>,
}

impl State {
    // 当前目录用于打开文件，待生效路径与继承关系供表单独立展示。
    fn snapshot(&self, home: &Path) -> serde_json::Value {
        let next = self.pending.as_ref().map_or(&self.active, |plan| &plan.next);
        let mut snapshot = serde_json::json!({
            "active": self.active.resolve(home), "next": next.resolve(home),
            "overrides": {"data":next.data,"config":next.config},
            "pending": self.pending.is_some(), "error": self.error
        });
        self.add_error_details(&mut snapshot);
        snapshot
    }

    // 仅结构化失败才带稳定错误码；普通 I/O 失败继续只显示已有诊断。
    fn add_error_details(&self, snapshot: &mut serde_json::Value) {
        if let Some(code) = &self.error_code {
            snapshot["errorCode"] = code.as_str().into();
            if !self.error_params.is_empty() {
                snapshot["errorParams"] = serde_json::json!(self.error_params);
            }
        }
    }

    fn clear_error(&mut self) {
        self.error = None;
        self.error_code = None;
        self.error_params.clear();
    }

    fn save_error(&mut self, error: io::Error) {
        // 无结构化字段的本次失败不能继承上次的错误码或参数。
        self.clear_error();
        self.error = Some(error.to_string());
        if let Some(issue) = error.into_inner().and_then(|source| source.downcast::<UiIssue>().ok()) {
            self.error_code = Some(issue.code.into());
            self.error_params = issue.params;
        }
    }

    fn schedule(&mut self, home: &Path, edit: (&str, Option<&Path>)) -> io::Result<Option<Choices>> {
        // 已排队的修改在同一目录锁内合并，连续修改不同位置不会互相覆盖。
        let (key, value) = edit;
        let mut next = self.pending.as_ref().map_or(&self.active, |plan| &plan.next).clone();
        *next.field(key)? = value.map(selected_directory).transpose()?;
        let paths = next.resolve(home);
        let active = self.active.resolve(home);
        layout::validate(home, &active, &paths)?;
        check_development_layouts(&[&active, &paths])?;
        // 变更顺序独立于点击次序。回到同一布局时只更新继承关系，无需复制。
        let before = if active == paths {
            self.pending = None;
            Some(std::mem::replace(&mut self.active, next))
        } else {
            self.pending = Some(self.plan_transfer(home, (key, next), (&active, &paths))?);
            None
        };
        self.clear_error();
        Ok(before)
    }

    fn plan_transfer(&self, home: &Path, (key, next): (&str, Choices), (active, paths): (&Paths, &Paths)) -> io::Result<Plan> {
        // 每次独立计划有自己的发布标记；编辑待办仍沿用标记以识别已发布的目标。
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?;
        let id =
            self.pending.as_ref().map(|plan| plan.id.clone()).unwrap_or_else(|| format!("{}-{}", std::process::id(), stamp.as_nanos()));
        let previous = self.pending.as_ref().map(|plan| (plan.next.resolve(home), plan));
        let selected = if key == "data" { &paths.data } else { &paths.config };
        let (parents, targets) = target::plan_targets((active, paths), selected, previous)?;
        Ok(Plan { id, parents, targets: Some(targets), next })
    }
}

// 文件选择器可以返回用户主动选中的目录别名，只存储其规范绝对地址。
fn selected_directory(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::other("请选择绝对目录"));
    }
    let path = path.canonicalize()?;
    Root::open_dir(&path)?;
    Ok(path)
}

/// 原生服务按活动快照解析数据和配置，读取路径本身无需创建目录。
pub(super) fn active(home: &Path) -> io::Result<Paths> {
    let paths = raw_active(home)?;
    check_development_layouts(&[&paths])?;
    Ok(paths)
}

fn raw_active(home: &Path) -> io::Result<Paths> {
    let snapshot = control::stored_state(home).map_err(|error| binding::evidence_error("layout", &defaults(home).data, error))?;
    let paths = snapshot.active.resolve(home);
    layout::validate_layout(home, &paths)?;
    Ok(paths)
}

pub(super) fn authorized_data(paths: &Paths) -> io::Result<File> {
    binding::lookup(paths, "data", |roots, _| roots.data.open_verified(&paths.data, "data"))
}

pub(super) fn authorized_config(paths: &Paths, data: Option<&File>) -> io::Result<File> {
    binding::lookup(paths, "config", |roots, inherits| roots.config(paths, data, inherits))
}

fn observe_roots<T>(role: &str, verify: impl FnOnce(&binding::Roots, &Paths, bool) -> io::Result<T>) -> io::Result<Option<T>> {
    let home = user_dir::storage_base()?;
    let default = defaults(&home);
    let path = if role == "config" { &default.config } else { &default.data };
    let evidence = |error| binding::evidence_error(role, path, error);
    let directory = control::existing_optional(&home).map_err(evidence)?;
    let state = control::stored_state(&home).map_err(evidence)?;
    let paths = state.active.resolve(&home);
    layout::validate_layout(&home, &paths)?;
    check_development_layouts(&[&paths])?;
    let legacy;
    let roots = match &state.roots {
        Some(roots) => roots,
        None if binding::first_use(&home, &state, directory.as_ref()).map_err(evidence)? => return Ok(None),
        None => {
            legacy = binding::legacy(&home, &state, directory.as_ref())?;
            legacy.as_ref().ok_or_else(|| binding::unverified(role, path, "固定索引没有可信的活动布局"))?
        }
    };
    verify(roots, &paths, state.active.config.is_none()).map(Some)
}

/// 只有已授权的根或未经使用的默认布局允许读取业务数据。
pub(crate) fn check_observed_roots() -> io::Result<()> {
    observe_roots("layout", binding::Roots::open_verified).map(drop)
}

pub(crate) fn read_config_root() -> io::Result<Option<File>> {
    observe_roots("config", |roots, paths, inherits| roots.config(paths, None, inherits))
}

/// 失败的迁移可以继续使用旧布局打开界面，自动清理应等原启动交接完成。
pub(crate) fn cache_layout_ready() -> io::Result<()> {
    let control = Control::current()?;
    let state = control.state()?;
    if let Some(error) = state.error {
        return Err(io::Error::other(format!("存储迁移尚未完成：{error}")));
    }
    if state.pending.is_some() {
        return Err(io::Error::other("存储路径迁移尚未完成"));
    }
    Ok(())
}

/// 未自定义位置时，数据和配置都从当前环境的基目录派生。
pub(super) fn defaults(home: &Path) -> Paths {
    Choices::default().resolve(home)
}

/// 每个打开桌面、宿主或配置助手的会话持有共享租约，迁移需取得同一目录的独占租约。
pub fn storage_session(activate: bool) -> io::Result<File> {
    Control::current()?.session(activate)
}

/// Native writers may establish first-use authority before taking a shared lease.
pub fn writer_session() -> io::Result<File> {
    Control::current()?.writer_session()
}

#[cfg(test)]
pub(super) fn initialize_for_test(base: &Path) -> io::Result<()> {
    Control::at(base.to_owned())?.writer_session().map(drop)
}

/// 保持索引及独占会话租约；此区内的快照读取不会重复取锁。
pub(crate) fn exclusive<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    Control::current()?.exclusive(f)
}

pub(crate) fn startup_gate() -> io::Result<File> {
    let gate = Control::current()?.startup_gate()?;
    // 等待时不持有索引锁，前一实例仍可解析活动根并完成业务初始化。
    gate.lock()?;
    Ok(gate)
}

/// 校验、还原及原迁移交接期间始终固定同一布局。
pub(crate) fn recovery_session(f: impl FnOnce(bool) -> io::Result<bool>) -> io::Result<File> {
    Control::current()?.recovery_session(f)
}

pub(crate) fn observe<T>(read: impl FnOnce(bool) -> io::Result<T>) -> io::Result<T> {
    Control::current()?.observe(read)
}

/// 没读到的资源树不冒充已就绪或缺失；明确忙碌时窗口仍可使用独立的业务数据库。
pub(in crate::server) fn storage_bootstrap(resources: StartupResources, out: impl io::Write) -> io::Result<()> {
    let control = Control::current()?;
    write_snapshot((&control.home, &control.state()?), resources, out)
}

fn write_snapshot((home, state): (&Path, &State), resources: StartupResources, out: impl io::Write) -> io::Result<()> {
    let mut snapshot = state.snapshot(home);
    let flag = match resources {
        StartupResources::Ready => None,
        StartupResources::Missing => Some("resourceMissing"),
        StartupResources::Busy => Some("resourceBusy"),
    };
    if let Some(flag) = flag {
        snapshot[flag] = true.into();
    }
    Ok(serde_json::to_writer(out, &snapshot)?)
}

/// 迁移和恢复均只允许为本轮重新核实的待办申请重启。
/// 控制标志与展示快照一同送达，窗口无需从旧报告推导权限。
pub(crate) fn restart_reply(snapshot: serde_json::Value) -> serde_json::Value {
    let mut reply = serde_json::json!({"restart": snapshot["pending"] == true});
    reply["value"] = snapshot;
    reply
}

/// 设置和重启请求都不直接切换路径，迁移由下一次离线启动执行。
pub fn ui_storage(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    let control = Control::current()?;
    let mut state = control.state()?;
    if matches!(args, [action] if action == "restart") {
        return Ok(serde_json::to_writer(out, &restart_reply(state.snapshot(&control.home)))?);
    }
    apply_storage_command(&control, &mut state, args)?;
    write_snapshot((&control.home, &state), StartupResources::Ready, out)
}

fn apply_storage_command(control: &Control, state: &mut State, args: &[OsString]) -> io::Result<()> {
    match args {
        [] => {}
        [action] if action == "cancel" => {
            // 取消只撤销待办，当前已发布的位置以及原件都保留。
            if state.pending.take().is_some() || state.error.is_some() {
                state.clear_error();
                control.save(state)?;
            }
        }
        [action, key, rest @ ..] if action == "set" && rest.len() <= 1 => {
            let field = key.to_str().ok_or_else(|| io::Error::other("存储字段无效"))?;
            schedule_storage(control, state, (field, rest.first().map(Path::new)))?;
        }
        _ => return Err(io::Error::other("存储位置命令无效")),
    }
    Ok(())
}

fn schedule_storage(control: &Control, state: &mut State, edit: (&str, Option<&Path>)) -> io::Result<()> {
    if !matches!(edit.0, "data" | "config") {
        return Err(io::Error::other("存储字段无效"));
    }
    control.initialize_for_schedule(state)?;
    let before = state.schedule(&control.home, edit)?;
    let Some(before) = before.filter(|before| !state.active.same_overrides(before)) else {
        return control.save(state);
    };
    // 物理位置没变也可能改变继承规则，只有重新打开原布局后才发布恢复点。
    let paths = before.resolve(&control.home);
    let roots = state.roots.as_ref().ok_or_else(|| binding::unverified("layout", &paths.data, "活动布局尚未核验"))?;
    roots.open_verified(&paths, before.config.is_none())?;
    control.save_active((&before, roots), state)
}
