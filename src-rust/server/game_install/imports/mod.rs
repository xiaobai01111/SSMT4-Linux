//! 外部正文有独立登记。它能定位和启动，但不是受管安装的校验或删除凭据。
//!
//! 资源时效、外部文件可用性与任务归属互不替代。管理路径按活动根计算；
//! 只记录外部源的规范路径和身份，不承诺外盘一直在线。

mod entry;
pub(crate) mod recovery;
mod source;
mod store;
mod windows;
mod workspace;

#[cfg(test)]
mod tests;

use super::{layout, manifest, prefix_launcher::PrefixLauncher, registry};
use crate::server::filesystem::UserDirs;
use crate::server::game_launch::profile::RuntimeMode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub(crate) use store::{bind, forget, lookup};

/// 渠道和入口来自服务确认，只有外部模式持有自己的新任务与 Prefix。
pub(crate) struct Spec<'a> {
    pub(crate) game: &'a str,
    pub(crate) folder: &'a str,
    pub(crate) root: &'a Path,
    pub(crate) channel: &'a str,
    pub(crate) entry: &'a str,
    // 显式重提相同路径也代表用户确认，不能靠比较新旧登记来推断。
    pub(crate) explicit_entry: bool,
    pub(crate) launcher: Option<&'a PrefixLauncher>,
    pub(crate) associated: Option<i64>,
}

// 绑定中的可选收据供状态读取；模式由登记的工作区令牌决定，不从当前收据猜测。
#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Binding {
    #[serde(with = "recovery::decimal_id")]
    pub(crate) job_id: i64,
    pub(crate) folder: String,
    pub(crate) root: PathBuf,
    pub(crate) channel: String,
    pub(crate) entry: String,
    #[serde(rename = "prefixLauncher", deserialize_with = "Deserialize::deserialize")]
    pub(crate) launcher: Option<PrefixLauncher>,
    root_id: source::Identity,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    workspace_token: Option<String>,
    #[serde(skip)]
    // 关联仍可离线或失去原任务；缺收据不把关联变成独立启动授权。
    receipt: Option<registry::Installed>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    drive_relative: Option<String>,
}

// 离线或代换不删除登记；路径恢复时可沿用同一任务和用户数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ImportState {
    Ready,
    Offline,
    Changed,
    MissingEntry,
    AccessDenied,
    RuntimeMismatch,
    Unknown,
}

// 状态、错误码、宿主提示和恢复文案共享一份关联表，双向转换不会漏掉新增的状态。
type Problem = (&'static str, &'static str, &'static str);

impl ImportState {
    const PROBLEMS: [(Self, Problem); 6] = [
        (Self::Offline, ("GAME_IMPORT_OFFLINE", "导入的游戏源目录离线", "dataRecovery.reason.importOffline")),
        (Self::Changed, ("GAME_IMPORT_CHANGED", "导入的源目录或工作区已变化", "dataRecovery.reason.importChanged")),
        (
            Self::MissingEntry,
            ("GAME_IMPORT_MISSING_ENTRY", "导入的游戏入口已丢失，请更正游戏入口", "dataRecovery.reason.importMissingEntry"),
        ),
        (
            Self::AccessDenied,
            ("GAME_IMPORT_ACCESS_DENIED", "无法访问导入的游戏目录、入口或工作区，请检查权限", "dataRecovery.reason.importAccessDenied"),
        ),
        (
            Self::RuntimeMismatch,
            (
                "GAME_IMPORT_RUNTIME_MISMATCH",
                "入口与运行模式不符。Proton 及官方启动器需要 .exe，Linux 原生入口需要执行权限。请保存运行模式或更正入口。",
                "dataRecovery.reason.importUnknown",
            ),
        ),
        (Self::Unknown, ("GAME_IMPORT_STATUS_UNKNOWN", "无法核验导入的游戏目录、入口或工作区", "dataRecovery.reason.importUnknown")),
    ];

    fn details(self) -> Problem {
        Self::PROBLEMS.into_iter().find_map(|(state, info)| (state == self).then_some(info)).expect("已验证的导入没有错误")
    }

    fn from_code(code: &str) -> Option<Self> {
        Self::PROBLEMS.into_iter().find_map(|(state, info)| (info.0 == code).then_some(state))
    }

    fn error(self) -> io::Error {
        let (code, message, _) = self.details();
        io::Error::other(crate::UiIssue::new(code, message))
    }

    fn require_ready(self) -> io::Result<()> {
        if self == Self::Ready { Ok(()) } else { Err(self.error()) }
    }

    fn allow_missing_entry(self) -> io::Result<()> {
        if self == Self::MissingEntry { Ok(()) } else { self.require_ready() }
    }
}

// 更新回执复用文本列存放已分类的错误码，查询时再投影文案和错误码。
pub(super) fn update_issue(stored: &str) -> Option<(&'static str, &'static str)> {
    let (code, message, _) = ImportState::from_code(stored)?.details();
    Some((code, message))
}

// 游戏状态并列返回标准安装与外部导入，未登记时才省去外部目录对象。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportStatus {
    pub(crate) job_id: String,
    // 关联可位于原任务的 C: 中；此时按当前 Prefix 定位而不指向迁移备份。
    pub(crate) root: PathBuf,
    pub(crate) game_dir: PathBuf,
    pub(crate) prefix: PathBuf,
    pub(crate) entry: String,
    pub(crate) channel: String,
    pub(crate) associated: bool,
    // 仅供界面选择维护入口；已关联的发行商启动器仍由 associated 单独表示。
    pub(crate) prefix_launcher: bool,
    pub(crate) state: ImportState,
    // 只供用户交给发行商启动器，不作为独立模式的启动入口。
    pub(crate) windows_path: Option<String>,
}

impl Binding {
    pub(super) fn saved_mode(&self, db: &rusqlite::Connection, game: &str) -> io::Result<RuntimeMode> {
        // 仅关联的正文不承担直接启动职责，始终遵守原受管启动器的 Windows 约束。
        if self.associated() { Ok(RuntimeMode::Proton) } else { RuntimeMode::saved(db, game) }
    }

    pub(crate) fn associated(&self) -> bool {
        self.workspace_token.is_none()
    }

    /// 管理用户 Mod 等同级目录时，只借独立工作区的令牌，不要求原盘在线。
    pub(crate) fn workspace(&self) -> io::Result<File> {
        let token = self.workspace_token.as_deref().ok_or_else(|| invalid("关联不持有独立导入工作区"))?;
        workspace::owned_task(&UserDirs::current()?.data_dir(), self, token)
    }

    /// 更新只借用通过登记和映射双重验证的源根；缺失的入口交由冻结目标修复。
    pub(crate) fn update_root(&self) -> io::Result<File> {
        if self.associated() || self.launcher.is_some() {
            return Err(invalid("发行商启动器管理的游戏正文不能在此更新"));
        }
        let data = UserDirs::current()?.data_dir();
        let root = self.open_root(&data, &self.root).map_err(ImportState::error)?;
        self.mapping(&data, &self.root).map_err(ImportState::error)?;
        entry::stored(&root, &self.entry).allow_missing_entry()?;
        Ok(root)
    }

    fn root_at(&self, data: &Path) -> Cow<'_, Path> {
        // 优先定位当前 Prefix，绝不通过旧的绝对路径访问迁移备份。
        self.drive_relative
            .as_ref()
            .map_or_else(|| Cow::Borrowed(self.root.as_path()), |path| Cow::Owned(windows::drive_path(data, self.job_id).join(path)))
    }

    /// 状态查询只确认位置及入口可用，不散列外部文件，也不创建工作区。
    pub(super) fn status(&self, mode: RuntimeMode) -> io::Result<ImportStatus> {
        let paths = layout::paths(self.job_id, &self.folder)?;
        let data = UserDirs::current()?.data_dir();
        let root = self.root_at(&data);
        let (state, windows_path) = self.inspect(&data, &root, Some(mode));
        Ok(ImportStatus {
            job_id: self.job_id.to_string(),
            root: root.into_owned(),
            game_dir: paths.game,
            prefix: paths.prefix,
            entry: self.entry.clone(),
            channel: self.channel.clone(),
            associated: self.associated(),
            prefix_launcher: self.launcher.is_some(),
            state,
            windows_path,
        })
    }

    // 只给仍归属于当前 C: 收据的正文授权，不把盘符提示作为启动路径。
    pub(crate) fn publisher_body(&self, job: i64) -> io::Result<PathBuf> {
        if self.job_id != job || !self.associated() {
            return Err(invalid("请先为当前受管启动器关联游戏正文。"));
        }
        let data = UserDirs::current()?.data_dir();
        let root = self.root_at(&data);
        // 用同一入口检查执行 Windows 路径和读取权限校验，不能借原生配置绕过 .exe 规则。
        self.inspect(&data, &root, Some(RuntimeMode::Proton)).0.require_ready()?;
        if self.entry.is_empty() {
            return Err(invalid("请在已关联的游戏目录中选择游戏正文的 .exe 入口。"));
        }
        // 根已规范化，检查时根和相对入口均未经过符号链接。
        let mut entry = root.into_owned();
        entry.push(&self.entry);
        Ok(entry)
    }

    pub(in crate::server) fn launch_target(&self, mode: RuntimeMode) -> io::Result<Value> {
        self.check_independent(mode)?;
        let paths = layout::paths(self.job_id, &self.folder)?;
        Ok(json!({"taskId": self.job_id.to_string(), "gameDir": paths.game,
            "entry": self.entry, "prefix": paths.prefix, "imported": true, "importRoot": self.root, "prefixLauncher": self.launcher, "version": null}))
    }

    // 部署也要验证原盘与私有工作区，但不需要序列化启动参数。
    pub(in crate::server) fn check_independent(&self, mode: RuntimeMode) -> io::Result<()> {
        // 关联由现有受管路径启动，绝不把外部正文作为备用启动入口。
        if self.associated() {
            return Err(invalid("关联正文不能代替受管启动器"));
        }
        self.inspect(&UserDirs::current()?.data_dir(), &self.root, Some(mode)).0.require_ready()
    }

    // 文件证据不足不丢弃登记；读取登记或活动布局失败仍由调用者报告。
    fn inspect(&self, data: &Path, root: &Path, mode: Option<RuntimeMode>) -> (ImportState, Option<String>) {
        let checked = self.open_root(data, root).and_then(|dir| self.mapping(data, root).map(|hint| (dir, hint)));
        match checked {
            Ok((dir, hint)) => (self.entry_state(&dir, mode), hint),
            Err(state) => (state, None),
        }
    }

    fn open_root(&self, data: &Path, root: &Path) -> Result<File, ImportState> {
        let dir = source::attached(root, &self.root_id)?;
        // 仅已登记的 C: 相对正文可位于活动数据根内，且不回退旧的绝对位置。
        if self.drive_relative.is_none() && source::overlaps(root, data).map_err(|e| source::probe_error(&e))? {
            return Err(ImportState::Changed);
        }
        Ok(dir)
    }

    fn mapping(&self, data: &Path, root: &Path) -> Result<Option<String>, ImportState> {
        match self.workspace_token.as_deref() {
            Some(token) => workspace::verify(data, self, token).map(|()| None),
            None => self.windows_path(data, root).map_err(|e| source::mapping_error(&e)),
        }
    }

    fn windows_path(&self, data: &Path, root: &Path) -> io::Result<Option<String>> {
        let receipt = self.receipt.as_ref().ok_or_else(|| invalid("原受管启动器的登记已变化"))?;
        let prefix = windows::prefix(data, receipt)?;
        if let Some(relative) = &self.drive_relative {
            windows::check_body(&prefix, Path::new(relative), &self.root_id)?;
        }
        windows::root_path(&prefix, root)
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
