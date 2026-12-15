//! 将组件标识及其目录、收据和归档资格绑定到同一份已验证的资源声明。

mod archive;
mod registry;
mod validate;

pub(super) use archive::Archive;
pub(crate) use registry::executable_candidates;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::{collections::BTreeMap, io};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Component {
    #[serde(rename = "id")]
    public_id: String,
    // 公开名称可以调整，数据库、游戏档案及旧库继续使用持久身份。
    storage: String,
    // 显示信息随公开目录出站，内部来源及归档路径留在宿主。
    label: String,
    navigation: String,
    // UI 与 CLI 按同一操作集合检查，显示标题不能授予安装权限。
    actions: Vec<Action>,
    #[serde(default)]
    setup: bool,
    // 安装路径独立于可翻译的标题。已发布的类别保留既有目录与收据。
    directory: String,
    source: String,
    marker: String,
    archive: Archive,
    #[serde(default)]
    // 外部发现使用已有的单一登记库，不能让两个组件同时认领导入历史。
    external_discovery: bool,
    #[serde(default)]
    legacy_choices: BTreeMap<String, LegacyChoice>,
}

#[derive(Clone, Copy, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Action {
    Local,
    Remote,
    Install,
    Remove,
    Import,
    Forget,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LegacyChoice {
    pub label: String,
    pub family: Option<String>,
    pub source: Option<String>,
    pub suffix: Option<String>,
    pub directory: Option<bool>,
}

/// 从进程固定的运行快照取得经过验证的组件身份。
#[derive(Clone, Copy)]
pub(crate) struct Kind(&'static Component);

// 历史仅核对标识语法，当前操作再以注册表提供权限与目录。
pub(crate) fn valid_id(id: &str) -> bool {
    const RESERVED: &[&str] = &["game", "migoto", "remote_mod", "launcher_installer", "constructor", "prototype", "__proto__"];
    (1..=48).contains(&id.len())
        && id.bytes().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        && !RESERVED.contains(&id)
}

impl Kind {
    pub(crate) fn all() -> io::Result<impl Iterator<Item = Self>> {
        Ok(registry::current()?.iter().map(Self))
    }

    pub(crate) fn resolve(id: &str) -> io::Result<Self> {
        Self::all()?
            .find(|kind| kind.id() == id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("未知或未声明的兼容组件：{id}")))
    }

    // 桌面只接受当前公开标识，旧命令和持久层用 resolve 进入同一物理库。
    pub(super) fn resolve_public(id: &str) -> io::Result<Self> {
        Self::all()?
            .find(|kind| kind.0.public_id == id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("运行模块 componentLibraries 未声明组件：{id}")))
    }

    // SQLite、任务缓存和游戏档案只保存发布后固定的标识。
    pub(crate) fn id(self) -> &'static str {
        &self.0.storage
    }

    pub(crate) fn label(self) -> &'static str {
        &self.0.label
    }

    // 发布名称独立于标识，支持沿用发布目录与旧工具约定的大小写。
    pub(super) fn installed_directory(self) -> &'static str {
        &self.0.directory
    }

    // 只读受信任资源提供的发行清单路径，命令不接收任意地址。
    pub(crate) fn source(self) -> &'static str {
        &self.0.source
    }

    // 回执路径由声明限定，读取离线目录时不会经过显示标题。
    pub(super) fn marker(self) -> &'static str {
        &self.0.marker
    }

    pub(super) fn archive(self) -> &'static Archive {
        &self.0.archive
    }

    pub(crate) fn required_files(self) -> &'static [String] {
        match self.archive() {
            Archive::Executable { required, .. } => required,
            Archive::WindowsLibraries { .. } => &[],
        }
    }

    pub(crate) fn executable(self) -> Option<&'static str> {
        match self.archive() {
            Archive::Executable { entry, .. } => Some(entry),
            Archive::WindowsLibraries { .. } => None,
        }
    }

    // 只有明确提供诊断文件的工具才探测其构建标识。
    pub(crate) fn version_file(self) -> Option<&'static str> {
        match self.archive() {
            Archive::Executable { version_file, .. } => version_file.as_deref(),
            Archive::WindowsLibraries { .. } => None,
        }
    }

    pub(super) fn external_discovery(self) -> bool {
        self.0.external_discovery
    }

    pub(super) fn require(self, action: Action) -> io::Result<()> {
        if self.0.actions.contains(&action) {
            return Ok(());
        }
        let issue = crate::UiIssue::new("VERSION_LIBRARY_UNSUPPORTED", format!("资源声明未启用 {} 的该版本库操作。", self.label()));
        Err(io::Error::new(io::ErrorKind::Unsupported, issue))
    }

    // 归档证据与本机路径由 Rust 使用，浏览目录只提供显示和操作字段。
    pub(super) fn public(self) -> serde_json::Value {
        serde_json::json!({
            "id":self.0.public_id, "label":self.label(), "navigation":self.0.navigation, "storage":self.id(),
            "actions":self.0.actions, "setup":self.0.setup
        })
    }

    // 老档案中的选择项由此映射到可唯一验证的已安装版本。
    pub(crate) fn legacy_choices(self) -> &'static BTreeMap<String, LegacyChoice> {
        &self.0.legacy_choices
    }
}

impl PartialEq for Kind {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}

impl Eq for Kind {}

// 稳定标识是持久表示；撤下组件后，只有历史查看接受语法有效的旧值。
impl Serialize for Kind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for Kind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::resolve(&String::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}
