//! App 通过 Config 访问磁盘上的用户配置。每次操作都重新读取，以已有文件为准。

mod backup;
mod database_file;
pub(super) mod game;
pub(super) mod github_token;
pub(super) mod home_games;
mod migration;
mod preferences;
pub(super) mod remote_token;
pub(super) mod storage;
#[cfg(test)]
mod tests;
pub(super) mod validation;

use super::filesystem::{UserDirs, descriptor};
use super::metadata::{self, configuration};
#[cfg(ssmt4_database_dev)]
pub(crate) use database_file::{check_development_database_file, first_database_sidecar};
pub(crate) use database_file::{check_storage_database, database_file_exists};
pub(crate) use preferences::ui_language;
pub use preferences::ui_preferences;
#[cfg(test)]
use std::path::PathBuf;
use std::{collections::BTreeMap, fs::File, io, path::Path};
use storage::{Target, read_file, replace_prechecked};
use validation::render_document;

/// 值保留原有空格、等号和 Unicode 字符。文件头由 Config 管理。
pub(crate) type Settings = BTreeMap<String, String>;
const VERSION: &str = "3";
const LANGUAGE: &str = "language";
const INSTALL_DIR: &str = "install_dir";
pub(crate) const DATABASE_FILE: &str = "ssmt4.sqlite3";

/// 同一个游戏标识同时决定文件路径和文件头，载入时两者必须一致。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scope<'a> {
    Global,
    Game(&'a str),
}

pub(crate) struct Config {
    #[cfg(test)]
    root: PathBuf,
    directory: File,
    _layout: Option<File>,
}

// 作用域和固定父目录共同标识同一份文档；凭据与落盘使用这同一对值。
struct Document<'a> {
    scope: Scope<'a>,
    target: Target<'a>,
}

impl Config {
    /// 业务库与配置共享这个已核验的父目录，而不是再次解析活动路径。
    pub(crate) fn directory_handle(&self) -> &File {
        &self.directory
    }

    /// 会话租约固定活动布局，配置与数据库始终从该布局解析。
    pub(crate) fn for_user() -> io::Result<Self> {
        let layout = super::filesystem::locations::writer_session()?;
        let dirs = UserDirs::current()?;
        let root = dirs.config_dir();
        let directory = at_path(&root, dirs.open_config_root())?;
        at_path(&root, check_storage_database(&directory))?;
        Ok(Self {
            #[cfg(test)]
            root,
            directory,
            _layout: Some(layout),
        })
    }

    /// 首次加载创建文件，旧版本成功迁移后写回，读取有效的当前版本保留其字节和修改时间。
    pub(crate) fn load(&self, scope: Scope<'_>) -> io::Result<Settings> {
        self.with_file(scope, |target| self.locked_settings(Document { scope, target }, true, |_| None))
    }

    // 恢复报告异常时仍能读取独立配置，不借加载过程补写默认文件或迁移现场。
    pub(in crate::server) fn observe(&self, scope: Scope<'_>) -> io::Result<Settings> {
        self.with_file_inner(scope, false, |target| self.locked_settings(Document { scope, target }, false, |_| None)).or_else(|error| {
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
            Ok(default_settings(scope))
        })
    }

    /// 在锁内编辑最新值并保存，回调不得再次进入同一配置目录。
    pub(crate) fn save(&self, scope: Scope<'_>, edit: impl FnOnce(&mut Settings)) -> io::Result<Settings> {
        let update = |fields: &mut Settings| {
            let before = fields.clone();
            edit(fields);
            (before != *fields).then_some(before)
        };
        self.with_file(scope, |target| self.locked_settings(Document { scope, target }, true, update))
    }

    // edit 只在用户确实修改逻辑值后返回原件。纯读取不复制设置，也不会为默认值准备写者凭据。
    fn locked_settings(
        &self,
        document: Document<'_>,
        publish_defaults: bool,
        edit: impl FnOnce(&mut Settings) -> Option<Settings>,
    ) -> io::Result<Settings> {
        let Document { scope, target } = document;
        let source = storage::read_optional(target.1)?;
        let (mut fields, migrated) = match source.as_deref() {
            Some(text) => read_settings(scope, text)?,
            None => (Settings::default(), false),
        };
        match edit(&mut fields) {
            Some(before) => {
                let prior = self._layout.is_some().then_some(source.is_some().then_some(&before));
                document.publish(&fields, prior)?;
            }
            None if publish_defaults && migrated => document.publish(&fields, None)?,
            None if publish_defaults && self.creates_defaults(scope, source.is_none()) => {
                apply_defaults(scope, &mut fields);
                document.publish(&fields, None)?;
            }
            None => (),
        }
        apply_defaults(scope, &mut fields);
        Ok(fields)
    }

    // 临时配置没有固定库；生产布局只允许在首次启动时把缺失的全局文档写成默认值。
    fn creates_defaults(&self, scope: Scope<'_>, missing: bool) -> bool {
        match (missing, &self._layout, scope) {
            (true, None, _) => true,
            // 只有明确的首启许可才可落盘；失联时仍可使用内存默认值。
            (true, Some(_), Scope::Global) => matches!(metadata::first_boot(), Ok(true)),
            _ => false,
        }
    }

    pub(super) fn recovery_legacy_profiles(directory: &File) -> io::Result<Vec<(String, String)>> {
        configuration::legacy_profiles(directory)
    }

    /// 旧文档的归属与迁移仍在原配置锁内核验；只有数据库提交后才移除原字段。
    pub(crate) fn migrate_profile(&self, id: &str, store: impl FnOnce(Option<&str>) -> io::Result<bool>) -> io::Result<()> {
        let scope = Scope::Game(id);
        game::check_id(id)?;
        let lock = storage::lock_directory(self.directory_handle())?;
        let directory = match game::open_directory(&lock) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return store(None).map(drop),
            result => at_path(Path::new("games"), result)?,
        };
        with_target(&directory, Path::new(&format!("{id}.conf")), |target| {
            let Some(mut fields) = load_legacy_fields(scope, target.1)? else { return store(None).map(drop) };
            let Some(old) = fields.remove("profile_json") else { return store(None).map(drop) };
            storage::ensure_writable(target.0)?;
            // 局部修改检测到冲突时只返回当前档案，不能清除尚未迁移的原文。
            if !store(Some(&old))? {
                return Ok(());
            }
            // 游戏档案已由数据库写者提交，清理旧字段失败不能当成一次未保存。
            replace_prechecked(target, &render_document(scope, &fields)?)
        })
    }

    // 启动健康的旧档案不需要先发布迁移凭据；原文件留给正常读写或显式处理。
    pub(in crate::server) fn read_legacy_profile(&self, id: &str) -> io::Result<Option<String>> {
        let scope = Scope::Game(id);
        match self.with_file_inner(scope, false, |(_, path)| {
            let profile = load_legacy_fields(scope, path)?.and_then(|mut fields| fields.remove("profile_json"));
            Ok(profile)
        }) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            result => result,
        }
    }

    /// 可单独检查待提交的设置。缺失字段允许取默认值，显式给出的非法值会报错。
    pub(crate) fn validate(scope: Scope<'_>, fields: &Settings) -> io::Result<()> {
        if let Scope::Game(id) = scope {
            game::check_id(id)?;
        }
        validation::check_fields(scope, fields)
    }

    /// 锁定目录本身，文件被 rename 替换时锁仍有效。守卫在磁盘操作完成后释放。
    fn with_file<T>(&self, scope: Scope<'_>, operation: impl FnOnce(Target<'_>) -> io::Result<T>) -> io::Result<T> {
        self.with_file_inner(scope, true, operation)
    }

    fn with_file_inner<T>(&self, scope: Scope<'_>, create: bool, operation: impl FnOnce(Target<'_>) -> io::Result<T>) -> io::Result<T> {
        let lock = storage::lock_directory(self.directory_handle())?;
        match scope {
            Scope::Global => with_target(&lock, Path::new("global.conf"), operation),
            Scope::Game(id) => {
                game::check_id(id)?;
                let games = Path::new("games");
                let dir = at_path(games, game_directory(&lock, create))?;
                with_target(&dir, Path::new(&format!("{id}.conf")), operation)
            }
        }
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

// 只在写入路径上创建缺失的游戏目录；其他系统错误仍由配置层报告。
fn game_directory(lock: &File, create: bool) -> io::Result<File> {
    match game::open_directory(lock) {
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            storage::ensure_writable(lock)?;
            super::filesystem::open_child(lock, Path::new("games")).map_err(storage::read_only)
        }
        result => result,
    }
}

// 档案迁移与只读观察使用相同的文档归属、升级和验证规则。
fn load_legacy_fields(scope: Scope<'_>, path: &Path) -> io::Result<Option<Settings>> {
    storage::read_optional(path)?.map(|source| read_settings(scope, &source).map(|(fields, _)| fields)).transpose()
}

fn default_settings(scope: Scope<'_>) -> Settings {
    let mut fields = Settings::new();
    apply_defaults(scope, &mut fields);
    fields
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

// 只读游戏关联时仍使用正式文档头和版本规则，但不校验不参与备份的偏好。
pub(super) fn read_home_game_fields(source: &str) -> io::Result<Settings> {
    let mut fields = validation::read_document(Scope::Global, source)?;
    fields.retain(|key, _| key == "version" || home_games::is_field(key));
    migration::upgrade(Scope::Global, &mut fields)?;
    Ok(fields)
}

// 恢复合并不修改、补写或重新验证无关偏好的值。
pub(super) fn read_global_for_merge(source: &str) -> io::Result<Settings> {
    let mut fields = validation::read_document(Scope::Global, source)?;
    migration::upgrade(Scope::Global, &mut fields)?;
    Ok(fields)
}

// 读写都基于已经固定的实际父目录；诊断仅包含公开的配置角色。
fn with_target<T>(parent: &File, name: &Path, operation: impl FnOnce(Target<'_>) -> io::Result<T>) -> io::Result<T> {
    at_path(name, operation((parent, &descriptor(parent).join(name))))
}

impl Document<'_> {
    // 文件已替换后，只有同步目录并重新解析实际字节才能完成凭据。这里的失败不能当成未保存。
    fn publish(&self, fields: &Settings, prior: Option<Option<&Settings>>) -> io::Result<()> {
        Config::validate(self.scope, fields)?;
        storage::ensure_writable(self.target.0)?;
        // 最外层表示显式编辑；其内部的 None 表示此前文档不存在，而不是一份空配置。
        let text = render_document(self.scope, fields)?;
        let change = prior.map(|before| configuration::prepare_save(self.scope, before, fields)).transpose()?.flatten();
        replace_prechecked(self.target, &text).map_err(storage::read_only)?;
        let Some(id) = change else { return Ok(()) };
        let published = read_file(self.target.1)
            .and_then(|text| read_settings(self.scope, &text))
            .and_then(|(actual, _)| metadata::finish(Some(id), configuration::value(self.scope, &actual).as_ref()));
        published.map_err(metadata::unprotected)
    }
}

/// 保留 I/O 错误类别，供调用者区分文件缺失、权限不足及格式损坏。
fn at_path<T>(path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| {
        if crate::UiIssue::from_io(&error).is_some() {
            return error;
        }
        io::Error::new(error.kind(), format!("{}: {error}", public_location(path)))
    })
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
