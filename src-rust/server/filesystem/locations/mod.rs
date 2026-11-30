//! 启动索引独立于可迁移的数据。活动布局只在所有目标成功发布后切换。
//! 先按运行环境找到默认根，再从其中的索引读取活动位置；不能反过来从活动位置找索引。
//! 索引与会话锁不会随主数据复制，否则两个进程可能各自持有一把有效的锁。

mod archive;
mod control;
mod copy;
mod directory;
mod recovery;
mod transfer;

use super::{Root, user_dir};
use crate::UiIssue;
use control::Control;
pub(crate) use copy::backup_sqlite_snapshot;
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

#[derive(Deserialize, Serialize)]
/// 在复制任何数据前持久化请求，以便启动期间中断后继续。
struct Plan {
    id: String,
    next: Choices,
    // 只比较挂载路径不能识别换盘；发布父目录还必须匹配设备号与 inode。
    parents: Vec<(PathBuf, u64, u64)>,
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
        if let Some(code) = &self.error_code {
            snapshot["errorCode"] = code.as_str().into();
            if !self.error_params.is_empty() {
                snapshot["errorParams"] = serde_json::json!(self.error_params);
            }
        }
        snapshot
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
        transfer::validate(home, &active, &paths)?;
        check_development_layouts(&[&active, &paths])?;
        transfer::check_targets(&active, &paths, self.pending.as_ref().map(|p| p.id.as_str()))?;
        // 变更顺序独立于点击次序。回到同一布局时只更新继承关系，无需复制。
        let before = if active == paths {
            self.pending = None;
            Some(std::mem::replace(&mut self.active, next))
        } else {
            // 每次独立计划有自己的发布标记，崩溃恢复不会接管其他计划的副本。
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?;
            // 编辑待办仍沿用标记，便于识别上次发布但尚未提交的目标。
            let id =
                self.pending.as_ref().map(|plan| plan.id.clone()).unwrap_or_else(|| format!("{}-{}", std::process::id(), stamp.as_nanos()));
            self.pending = Some(Plan { id, parents: transfer::parents(&active, &paths)?, next });
            None
        };
        self.clear_error();
        Ok(before)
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
    let snapshot = control::stored_state(home)?;
    let paths = snapshot.active.resolve(home);
    transfer::validate_layout(home, &paths)?;
    Ok(paths)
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

/// 保持索引及独占会话租约；此区内的快照读取不会重复取锁。
pub(crate) fn exclusive<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    Control::current()?.exclusive(f)
}

#[cfg(ssmt4_database_dev)]
pub(crate) fn with_development_database<T>(reset: bool, work: impl FnOnce(super::UserDirs) -> io::Result<T>) -> io::Result<T> {
    let home = user_dir::user_home()?;
    let worktree = user_dir::storage_base()?;
    check_layout_overlap(&defaults(&worktree), &defaults(&home))?;

    let run = || {
        // 不创建生产索引；已有索引的活动布局在操作期间不能切换。
        let _production_index = match directory::existing(&user_dir::open_existing(&home)?) {
            Ok(index) => {
                index.try_lock_shared().map_err(io::Error::from)?;
                Some(index)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        work(super::UserDirs::current()?)
    };
    if reset {
        exclusive(run)
    } else {
        let _lease = storage_session(false)?;
        run()
    }
}

// 生产原始布局不得通过开发入口解析，否则比较会递归并失去模式隔离。
fn check_development_layouts(layouts: &[&Paths]) -> io::Result<()> {
    if super::super::development::storage_resources()?.is_none() {
        return Ok(());
    }
    let home = user_dir::user_home()?;
    let default = defaults(&home);
    for layout in layouts {
        check_layout_overlap(layout, &default)?;
    }
    let active = raw_active(&home)?;
    if active != default {
        for layout in layouts {
            check_layout_overlap(layout, &active)?;
        }
    }
    Ok(())
}

fn check_layout_overlap(development: &Paths, production: &Paths) -> io::Result<()> {
    use std::{fs, os::unix::fs::MetadataExt};

    fn identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
        match fs::metadata(path) {
            Ok(info) => Ok(Some((info.dev(), info.ino()))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    // 路径前缀挡住嵌套，目录身份补足不同路径绑定到同一目录的情况。
    for dev in [&development.data, &development.config] {
        let dev_identity = identity(dev)?;
        for prod in [&production.data, &production.config] {
            if dev.starts_with(prod) || prod.starts_with(dev) || (dev_identity.is_some() && dev_identity == identity(prod)?) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("开发存储 {} 与生产存储 {} 重叠；请为开发工作树选择独立目录", dev.display(), prod.display(),),
                ));
            }
        }
    }
    Ok(())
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

/// 桌面宿主持有会话租约时，须在启动 Chromium 前确定并创建档案目录。
pub fn desktop_profile() -> io::Result<PathBuf> {
    let dirs = super::UserDirs::current()?;
    user_dir::open_child(&dirs.open_data_dir()?, Path::new("electron"))?;
    Ok(dirs.data_dir().join("electron"))
}

/// 资源引导已固定活动布局并打开数据目录。首次缺失才提示渲染器读资源状态。
pub fn storage_bootstrap(resource_missing: bool, out: impl io::Write) -> io::Result<()> {
    let control = Control::current()?;
    let mut snapshot = control.state()?.snapshot(&control.home);
    if resource_missing {
        snapshot["resourceMissing"] = true.into();
    }
    Ok(serde_json::to_writer(out, &snapshot)?)
}

/// 只支持读取、选择单项和取消计划。路径切换由下一次离线启动执行。
pub fn ui_storage(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    let control = Control::current()?;
    let mut state = control.state()?;
    match args {
        [] => {}
        [action] if action == "cancel" => {
            // 取消只撤销待办，当前已发布的位置以及原件都保留。
            state.pending = None;
            state.clear_error();
            control.save(&state)?;
        }
        [action, key, rest @ ..] if action == "set" && rest.len() <= 1 => {
            let field = key.to_str().ok_or_else(|| io::Error::other("存储字段无效"))?;
            let before = state.schedule(&control.home, (field, rest.first().map(Path::new)))?;
            if let Some(before) = before
                && !state.active.same_overrides(&before)
            {
                control.save_active(&before, &state)?;
            } else {
                control.save(&state)?;
            }
        }
        _ => return Err(io::Error::other("存储位置命令无效")),
    }
    serde_json::to_writer(out, &state.snapshot(&control.home))?;
    Ok(())
}
