//! App 通过 Config 访问磁盘上的用户配置。每次操作都重新读取，以已有文件为准。

mod backup;
mod database_file;
pub(super) mod game;
pub(super) mod github_token;
mod home_games;
mod migration;
pub(super) mod nexus_token;
mod preferences;
pub(super) mod storage;
#[cfg(test)]
mod tests;
pub(super) mod validation;

use super::filesystem::{UserDirs, descriptor};
use super::metadata::{self, configuration};
#[cfg(ssmt4_database_dev)]
pub(crate) use database_file::{check_development_database_path, first_database_sidecar};
pub(crate) use database_file::{check_storage_database, database_file_exists};
pub use preferences::ui_preferences;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};
use storage::{read_file, replace};
use validation::render_document;

/// 值保留原有空格、等号和 Unicode 字符。文件头由 Config 管理。
pub(crate) type Settings = BTreeMap<String, String>;
const VERSION: &str = "2";
const LANGUAGE: &str = "language";
const INSTALL_DIR: &str = "install_dir";
pub(crate) const DATABASE_FILE: &str = "ssmt4.sqlite3";

/// 同一个游戏标识同时决定文件路径和文件头，载入时两者必须一致。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scope<'a> {
    Global,
    Game(&'a str),
}

impl Scope<'_> {
    /// 在根目录锁内解析文件路径，首次访问游戏时会创建其父目录。
    fn path(self, root: &Path) -> io::Result<PathBuf> {
        match self {
            Self::Global => Ok(root.join("global.conf")),
            Self::Game(id) => game::path(root, id),
        }
    }
}

pub(crate) struct Config {
    root: PathBuf,
    _layout: Option<std::fs::File>,
}

impl Config {
    /// App 共用此目录放置数据库。全局配置加载成功后目录已经存在。
    pub(crate) fn directory(&self) -> &Path {
        &self.root
    }

    /// 会话租约固定活动布局，配置与数据库始终从该布局解析。
    pub(crate) fn for_user() -> io::Result<Self> {
        let layout = super::filesystem::locations::storage_session(false)?;
        Ok(Self { root: checked_root(UserDirs::current()?)?, _layout: Some(layout) })
    }

    /// 首次加载创建文件，旧版本成功迁移后写回，读取有效的当前版本保留其字节和修改时间。
    pub(crate) fn load(&self, scope: Scope<'_>) -> io::Result<Settings> {
        self.with_file(scope, |path| self.locked_settings((scope, path), |_| None))
    }

    /// 在锁内编辑最新值并保存，回调不得再次进入同一配置目录。
    pub(crate) fn save(&self, scope: Scope<'_>, edit: impl FnOnce(&mut Settings)) -> io::Result<Settings> {
        let update = |fields: &mut Settings| {
            let before = fields.clone();
            edit(fields);
            (before != *fields).then_some(before)
        };
        self.with_file(scope, |path| self.locked_settings((scope, path), update))
    }

    // edit 只在用户确实修改逻辑值后返回原件。纯读取不复制设置，也不会为默认值准备写者凭据。
    fn locked_settings(
        &self,
        (scope, path): (Scope<'_>, &Path),
        edit: impl FnOnce(&mut Settings) -> Option<Settings>,
    ) -> io::Result<Settings> {
        let source = storage::read_optional(path)?;
        let (mut fields, migrated) = source.as_deref().map(|text| read_settings(scope, text)).transpose()?.unwrap_or_default();
        match edit(&mut fields) {
            Some(before) => {
                let prior = self._layout.is_some().then_some(source.is_some().then_some(&before));
                publish_config(path, (scope, &fields), prior)?;
            }
            None if migrated => publish_config(path, (scope, &fields), None)?,
            None if self.creates_defaults(scope, source.is_none())? => {
                apply_defaults(scope, &mut fields);
                publish_config(path, (scope, &fields), None)?;
            }
            None => (),
        }
        apply_defaults(scope, &mut fields);
        Ok(fields)
    }

    // 临时配置没有固定库；生产布局只允许在首次启动时把缺失的全局文档写成默认值。
    fn creates_defaults(&self, scope: Scope<'_>, missing: bool) -> io::Result<bool> {
        match (missing, &self._layout, scope) {
            (true, None, _) => Ok(true),
            (true, Some(_), Scope::Global) => metadata::first_boot(),
            _ => Ok(false),
        }
    }

    pub(super) fn recovery_legacy_profiles(config: &Path) -> io::Result<Vec<(String, String)>> {
        configuration::legacy_profiles(config)
    }

    /// 旧文档的归属与迁移仍在原配置锁内核验；只有数据库提交后才移除原字段。
    pub(crate) fn migrate_profile(&self, id: &str, store: impl FnOnce(Option<&str>) -> io::Result<()>) -> io::Result<()> {
        let scope = Scope::Game(id);
        self.with_file(scope, |path| {
            let Some(source) = storage::read_optional(path)? else {
                return store(None);
            };
            let (mut fields, _) = read_settings(scope, &source)?;
            let Some(old) = fields.remove("profile_json") else { return store(None) };
            store(Some(&old))?;
            // 游戏档案由数据库写者保护；旧 profile_json 不是第二份独立的配置。
            replace(path, &render_document(scope, &fields))
        })
    }

    /// 可单独检查待提交的设置。缺失字段允许取默认值，显式给出的非法值会报错。
    pub(crate) fn validate(scope: Scope<'_>, fields: &Settings) -> io::Result<()> {
        if let Scope::Game(id) = scope {
            game::check_id(id)?;
        }
        validation::check_fields(scope, fields)
    }

    /// 锁定目录本身，文件被 rename 替换时锁仍有效。守卫在磁盘操作完成后释放。
    fn with_file<T>(&self, scope: Scope<'_>, operation: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
        let lock = storage::lock_directory(&self.root)?;
        let root = descriptor(&lock);
        let path = scope.path(&root)?;
        let parent = match scope {
            Scope::Global => lock.try_clone()?,
            Scope::Game(_) => game::open_directory(&lock)?,
        };
        // 锁和实际父目录均持有到替换完成；展示配置角色，不把私有卷路径附在错误链上。
        let name = path.file_name().ok_or_else(|| invalid("配置文件名为空"))?;
        at_path(&path, operation(&descriptor(&parent).join(name)))
    }
}

/// 备份和恢复由调用者明确发起；启动时遇到损坏配置仍报告初始化失败。
#[cfg_attr(not(test), expect(dead_code, reason = "当前 App 启动路径只加载配置，备份和恢复供显式调用"))]
impl Config {
    /// 每个作用域保存最近一次成功备份。源文件缺失或无效时保留已有备份。
    pub(crate) fn backup(&self, scope: Scope<'_>) -> io::Result<()> {
        self.with_file(scope, |live| backup::create_backup(scope, live))
    }

    /// 允许恢复丢失或损坏的目标。整个校验、必要的升级与替换都在同一目录锁内完成。
    pub(crate) fn restore(&self, scope: Scope<'_>) -> io::Result<Settings> {
        self.with_file(scope, |live| backup::restore_backup(scope, live))
    }
}

/// 只填缺失键。全局语言取界面初始语言，游戏安装目录留空表示尚未指定。
fn apply_defaults(scope: Scope<'_>, fields: &mut Settings) {
    let (key, value) = match scope {
        Scope::Global => (LANGUAGE, "zh-CN"),
        Scope::Game(_) => (INSTALL_DIR, ""),
    };
    fields.entry(key.into()).or_insert_with(|| value.into());
}

/// 只在内存中解析和迁移；未设置字段不能变成显式默认值。
pub(super) fn read_settings(scope: Scope<'_>, source: &str) -> io::Result<(Settings, bool)> {
    let mut fields = validation::read_document(scope, source)?;
    let migrated = migration::upgrade(scope, &mut fields)?;
    Config::validate(scope, &fields)?;
    Ok((fields, migrated))
}

/// 只在已固定的活动布局中打开配置目录，确认主库完整后才向调用者交付路径。
fn checked_root(dirs: UserDirs) -> io::Result<PathBuf> {
    let root = dirs.config_dir();
    let data = dirs.open_data_dir()?;
    let directory = at_path(&root, dirs.open_config_dir(&data))?;
    at_path(&root, check_storage_database(&directory))?;
    Ok(root)
}

// 文件已替换后，只有同步目录并重新解析实际字节才能完成凭据。这里的失败不能当成未保存。
fn publish_config(path: &Path, (scope, fields): (Scope<'_>, &Settings), prior: Option<Option<&Settings>>) -> io::Result<()> {
    Config::validate(scope, fields)?;
    // 最外层表示显式编辑；其内部的 None 表示此前文档不存在，而不是一份空配置。
    let change = prior.map(|before| configuration::prepare_save(scope, before, fields)).transpose()?.flatten();
    replace(path, &render_document(scope, fields))?;
    let Some(id) = change else { return Ok(()) };
    let published = path
        .parent()
        .ok_or_else(|| invalid("配置目录缺失"))
        .and_then(storage::sync_directory)
        .and_then(|()| read_file(path))
        .and_then(|text| read_settings(scope, &text))
        .and_then(|(actual, _)| metadata::finish(Some(id), Some(&configuration::value(scope, &actual))));
    published.map_err(metadata::unprotected)
}

/// 保留 I/O 错误类别，供调用者区分文件缺失、权限不足及格式损坏。
fn at_path<T>(path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", public_location(path))))
}

// 仅显示应用定义的公开名称；自定义根目录与游戏文件名可能包含个人信息。
fn public_location(path: &Path) -> &str {
    match path.file_name().and_then(|name| name.to_str()) {
        Some(name @ ("config" | "global.conf" | DATABASE_FILE | "global.bak")) => name,
        _ if path.extension().is_some_and(|ext| ext == "bak") => "游戏配置备份",
        _ => "配置位置",
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
