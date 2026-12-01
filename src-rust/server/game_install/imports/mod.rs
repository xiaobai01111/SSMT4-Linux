//! 外部正文有独立登记。它能定位和启动，但不是受管安装的校验或删除凭据。
//!
//! 资源时效、外部文件可用性与任务归属互不替代。管理路径按活动根计算；
//! 只记录外部源的规范路径和身份，不承诺外盘一直在线。

pub(crate) mod recovery;
mod source;
mod store;
mod windows;
mod workspace;

#[cfg(test)]
mod tests;

use super::{layout, manifest, prefix_launcher::PrefixLauncher, registry};
use crate::server::filesystem::UserDirs;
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
        let token = self.workspace_token.as_deref().filter(|_| self.launcher.is_none());
        let token = token.ok_or_else(|| invalid("发行商启动器管理的游戏正文不能在此更新"))?;
        let data = UserDirs::current()?.data_dir();
        let root = match self.open_root(&data, &self.root)? {
            Ok(root) => root,
            Err(ImportState::Offline) => return Err(invalid("导入的游戏源目录离线")),
            Err(_) => return Err(invalid("导入的源目录身份已变化")),
        };
        workspace::verify(&data, self, token)?;
        Ok(root)
    }

    fn root_at(&self, data: &Path) -> Cow<'_, Path> {
        // 优先定位当前 Prefix，绝不通过旧的绝对路径访问迁移备份。
        self.drive_relative
            .as_ref()
            .map_or_else(|| Cow::Borrowed(self.root.as_path()), |path| Cow::Owned(windows::drive_path(data, self.job_id).join(path)))
    }

    /// 状态查询只确认位置及入口可用，不散列外部文件，也不创建工作区。
    pub(crate) fn status(&self) -> io::Result<ImportStatus> {
        let paths = layout::paths(self.job_id, &self.folder)?;
        let data = UserDirs::current()?.data_dir();
        let root = self.root_at(&data);
        let (state, windows_path) = self.inspect(&data, &root)?;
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
        if self.job_id != job || self.receipt.is_none() {
            return Err(invalid("请先为当前受管启动器关联游戏正文。"));
        }
        if self.entry.is_empty() {
            return Err(invalid("请在已关联的游戏目录中选择游戏正文的 .exe 入口。"));
        }
        manifest::validate_import_entry(&self.entry)?;
        let data = UserDirs::current()?.data_dir();
        let root = self.root_at(&data);
        match self.inspect(&data, &root)?.0 {
            ImportState::Ready => {
                // 根已规范化，检查时根和相对入口均未经过符号链接。
                let mut entry = root.into_owned();
                entry.push(&self.entry);
                Ok(entry)
            }
            ImportState::Offline => Err(invalid("关联的游戏正文目录离线。")),
            ImportState::Changed => Err(invalid("关联的游戏正文目录或启动器已变化，请重新关联。")),
            ImportState::MissingEntry => Err(invalid("关联的游戏正文入口已丢失或不可读，请更正游戏入口。")),
        }
    }

    pub(crate) fn launch_target(&self) -> io::Result<Value> {
        self.check_independent()?;
        let paths = layout::paths(self.job_id, &self.folder)?;
        Ok(json!({"taskId": self.job_id.to_string(), "gameDir": paths.game,
            "entry": self.entry, "prefix": paths.prefix, "imported": true, "prefixLauncher": self.launcher, "version": null}))
    }

    // 部署也要验证原盘与私有工作区，但不需要序列化启动参数。
    pub(crate) fn check_independent(&self) -> io::Result<()> {
        // 关联由现有受管路径启动，绝不把外部正文作为备用启动入口。
        if self.associated() {
            return Err(invalid("关联正文不能代替受管启动器"));
        }
        let (state, _) = self.inspect(&UserDirs::current()?.data_dir(), &self.root)?;
        match state {
            ImportState::Ready => Ok(()),
            ImportState::Offline => Err(invalid("导入的游戏源目录离线")),
            ImportState::Changed => Err(invalid("导入的源目录或工作区已变化")),
            ImportState::MissingEntry => Err(invalid("导入的游戏入口已丢失或不可读")),
        }
    }

    // 无法确定文件状态的 I/O 错误由调用者报告，不能误显示为某种可用状态。
    fn inspect(&self, data: &Path, root: &Path) -> io::Result<(ImportState, Option<String>)> {
        let dir = match self.open_root(data, root)? {
            Ok(dir) => dir,
            Err(state) => return Ok((state, None)),
        };
        let windows_path = match self.mapping(data, root) {
            Err(e) if source::missing_or_changed(&e) => return Ok((ImportState::Changed, None)),
            result => result?,
        };
        if !self.entry.is_empty() && !source::entry_present(&dir, &self.entry)? {
            return Ok((ImportState::MissingEntry, windows_path));
        }
        Ok((ImportState::Ready, windows_path))
    }

    fn open_root(&self, data: &Path, root: &Path) -> io::Result<Result<File, ImportState>> {
        let opened = source::attached(root, &self.root_id)?;
        // 活动 Prefix 搬家后仍要求原身份，不会改回曾经在线的绝对路径。
        if self.drive_relative.is_some() {
            return Ok(opened.map_err(|state| if root == self.root.as_path() { state } else { ImportState::Changed }));
        }
        // 当前数据根也可能被迁移到外部游戏树中，此时映射会回指任务自己的祖先。
        if opened.is_ok() && source::overlaps(root, data)? {
            return Ok(Err(ImportState::Changed));
        }
        Ok(opened)
    }

    fn mapping(&self, data: &Path, root: &Path) -> io::Result<Option<String>> {
        match self.workspace_token.as_deref() {
            Some(token) => workspace::verify(data, self, token).map(|()| None),
            None => self.windows_path(data, root),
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
