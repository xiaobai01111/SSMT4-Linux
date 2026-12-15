//! 受保护发行的身份及布局只由随包声明决定。线上目录仍须独立核验来源、签名和摘要。
mod storage;
use super::invalid;
use crate::server::game_install::manifest::{component_key, valid_id, validate_path};
use serde::Deserialize;
use std::{collections::BTreeSet, io, sync::LazyLock};
pub(super) use storage::storage;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    // 发行身份与显示名称分离，改名不能误用已确认的下载。
    id: String,
    files: [String; 3],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Compiler {
    id: String,
    library: String,
    // 压缩包内的成员路径与安装目录下的叶名称分开校验。
    member: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installer {
    // 安装器签名与解包后 DLL 的摘要凭据分别检查。
    id: String,
    library: String,
}

// 这些都是单层文件名或目录名，只有恢复路径允许显式列出多层分量。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Library {
    pub manifest: String,
    pub profile: String,
    pub backup: String,
    pub removed: String,
    pub empty: String,
    pub covers: Vec<String>,
    pub recovery: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Session {
    pub config: String,
    pub log: String,
    pub cache: String,
    // 手动安装允许上游沿用多个历史别名。只供读取禁用状态。
    pub disabled: Vec<String>,
}

// 归档布局与受签名成员按同一份声明核对。签名算法和公钥保持宿主限定。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImporterLayout {
    pub folder: String,
    pub library_folder: String,
    pub config: String,
    pub core: String,
    pub mods: String,
    pub shaders: String,
    pub excluded: Vec<String>,
    pub libraries: [String; 3],
    pub compiler: String,
    pub compiler_override: String,
}

impl ImporterLayout {
    fn validate(&self, storage: &storage::Storage) -> io::Result<()> {
        // 这些成员发布到同一任务根，直接部署的清单和程序不能被包目录遮挡。
        leaves([&self.folder, &self.library_folder, &storage.deployment_receipt, &storage.direct_bridge])?;
        leaves([&self.config, &self.core, &self.mods, &self.shaders].into_iter().chain(&self.libraries))?;
        if self.excluded.len() > 32
            || !self.libraries.iter().all(|name| name.ends_with(".dll") && name == &name.to_ascii_lowercase())
            || !self.libraries.contains(&self.compiler)
            || self.compiler.strip_suffix(".dll") != Some(&self.compiler_override)
        {
            return Err(malformed());
        }
        // Windows 端会再次逐项验签。声明只能选择当前桥接器能够复核的成员集合。
        let abi = super::registry::bundled_abi()?;
        if abi.importer_libraries.iter().collect::<BTreeSet<_>>() != self.libraries.iter().collect::<BTreeSet<_>>() {
            return Err(invalid("直启导入器声明的受签名成员与随包 Windows 桥接器能力不兼容。"));
        }
        self.excluded.iter().try_for_each(|path| validate_path(path))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    pub(super) session: Session,
    native: Package,
    installer: Installer,
    compiler: Compiler,
    pub(super) addon: [String; 3],
    pub(super) library: Library,
    proxy_library: String,
    adapter_config: String,
    importer: ImporterLayout,
    storage: Option<storage::Storage>,
}

// 分发索引可移动声明文件，诊断使用稳定的索引键定位配置。
fn malformed() -> io::Error {
    invalid("Runtime/sources.toml 引用的 artifactPolicy 模块中存在无效的受保护来源或文件声明。")
}

// 在读取文件之前就排除键冲突。大小写不同的叶名称在 Windows 下可能打开同一项。
fn leaves<'a>(values: impl IntoIterator<Item = &'a String>) -> io::Result<()> {
    // 统一检查所有相互可见的成员，避免按字符串原样比较时漏掉别名。
    let mut seen = BTreeSet::new();
    for name in values {
        validate_path(name)?;
        if name.contains(['/', '\\']) || !seen.insert(component_key(name)) {
            return Err(malformed());
        }
    }
    Ok(())
}

impl Library {
    fn validate(&self) -> io::Result<()> {
        let root = self.recovery.first().ok_or_else(malformed)?;
        // 恢复目录和临时副本必须隐藏，不能被扫描为可启用的 Mod。
        if !root.starts_with('.') || !self.backup.starts_with('.') || self.removed.starts_with('.') {
            return Err(malformed());
        }
        if self.recovery.len() > 8 || self.covers.len() > 32 || self.empty.len() > 65536 {
            return Err(malformed());
        }
        leaves(&self.recovery)?;
        leaves([&self.manifest, &self.profile, &self.backup, &self.removed, root].into_iter().chain(&self.covers))
    }
}

impl Policy {
    pub(super) fn registered_loader(&self, source: &str, native: bool) -> bool {
        source != self.compiler.id && source != self.installer.id && (source == self.native.id) == native
    }

    pub(super) fn compiler_library(&self) -> &str {
        &self.compiler.library
    }

    fn validate(&self) -> io::Result<()> {
        // 校验活动表后，文件碰撞检查始终使用随包声明的实际布置。
        let layout = storage::check_active(self.storage.as_ref())?;
        // 三种受保护的下载角色不可共享同一个来源 ID。
        let ids = [&self.native.id, &self.installer.id, &self.compiler.id];
        if !ids.iter().all(|id| valid_id(id)) {
            return Err(malformed());
        }
        leaves(ids)?;
        self.addon_layout()?;
        self.binary_members()?;
        self.compiler.validate()?;
        self.importer.validate(layout)?;
        self.library.validate()
    }

    fn addon_layout(&self) -> io::Result<()> {
        // 插件与日志、会话配置会出现在同一目录，必须一起检查重名。
        let session = &self.session;
        leaves(self.addon.iter().chain([&session.config, &session.log]))?;
        leaves([&session.cache])?;
        if session.disabled.is_empty() || session.disabled.len() > 32 || !session.disabled.iter().all(|id| valid_id(id)) {
            return Err(malformed());
        }
        leaves(&session.disabled)
    }

    fn binary_members(&self) -> io::Result<()> {
        // 仅允许已实现的动态库协议，不把任意程序文件视为可发布的成员。
        let names = self.native.files.iter().chain([&self.installer.library, &self.compiler.library]);
        leaves(names.clone())?;
        if !names.into_iter().all(|name| name.to_ascii_lowercase().ends_with(".dll")) {
            return Err(malformed());
        }
        leaves([&self.proxy_library, &self.adapter_config])?;
        if !self.proxy_library.to_ascii_lowercase().ends_with(".dll") || !self.adapter_config.to_ascii_lowercase().ends_with(".ini") {
            return Err(malformed());
        }
        Ok(())
    }
}

impl Compiler {
    fn validate(&self) -> io::Result<()> {
        // 归档成员用反斜杠分层，不允许混合分隔符、点段或重命名目标 DLL。
        let name = &self.member;
        let leaf = name.rsplit('\\').next();
        if name.contains('/') || leaf != Some(self.library.as_str()) {
            return Err(malformed());
        }
        validate_path(&name.replace('\\', "/"))
    }
}

pub(super) fn read_policy() -> io::Result<Policy> {
    let declaration: Policy = crate::distribution::runtime("artifactPolicy.toml")?;
    declaration.validate()?;
    Ok(declaration)
}

// 与游戏清单、加载器注册表分开初始化，缓存和恢复可先于任何游戏目录读取。
fn policy() -> io::Result<&'static Policy> {
    static POLICY: LazyLock<io::Result<Policy>> = LazyLock::new(read_policy);
    POLICY.as_ref().map_err(|e| invalid(e.to_string()))
}

pub(super) fn validate() -> io::Result<()> {
    policy().map(drop)
}

// 既有下载任务按保存的来源和版本恢复，入口负责先验证完整声明。
pub(super) fn native() -> io::Result<&'static str> {
    Ok(&policy()?.native.id)
}
pub(super) fn installer() -> io::Result<&'static str> {
    Ok(&policy()?.installer.id)
}
pub(super) fn compiler() -> io::Result<&'static str> {
    Ok(&policy()?.compiler.id)
}
pub(super) fn is_native(id: &str) -> bool {
    native().is_ok_and(|name| id == name)
}
pub(super) fn is_installer(id: &str) -> bool {
    installer().is_ok_and(|name| id == name)
}
pub(super) fn is_compiler(id: &str) -> bool {
    compiler().is_ok_and(|name| id == name)
}

// 挂载预检、安装和离线校验必须使用同一个编译器名称。
pub(crate) fn compiler_library() -> io::Result<&'static str> {
    Ok(&policy()?.compiler.library)
}
pub(super) fn installer_library() -> io::Result<&'static str> {
    Ok(&policy()?.installer.library)
}
pub(super) fn compiler_member() -> io::Result<&'static str> {
    Ok(&policy()?.compiler.member)
}

// 使用声明的成员顺序生成缓存指纹和版本回执，不依赖文件系统枚举顺序。
pub(super) fn files() -> io::Result<[&'static str; 3]> {
    Ok(policy()?.native.files.each_ref().map(String::as_str))
}

pub(crate) fn importer_layout() -> io::Result<&'static ImporterLayout> {
    Ok(&policy()?.importer)
}

// 下载成员与临时挂载槽分开声明；更换会话文件名不改变受保护发行包的成员。
pub(super) fn proxy_library() -> io::Result<&'static str> {
    Ok(&policy()?.proxy_library)
}

pub(super) fn adapter_config() -> io::Result<&'static str> {
    Ok(&policy()?.adapter_config)
}

// 插件、初始化模板和数据目录按协议顺序返回，调用方不自行推算扩展名。
pub(crate) fn addon_files() -> io::Result<[&'static str; 3]> {
    Ok(policy()?.addon.each_ref().map(String::as_str))
}

// 只有经过检查的叶名称可以交给私有挂载脚本。
pub(crate) fn session() -> io::Result<&'static Session> {
    Ok(&policy()?.session)
}

// 用户库内已存在的元数据与备份名也由安装时的同一份声明决定。
pub(super) fn library() -> io::Result<&'static Library> {
    Ok(&policy()?.library)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_redirects_are_rejected_before_staging() -> io::Result<()> {
        let read = || crate::distribution::runtime::<Policy>("artifactPolicy.toml");
        let mut value = read()?;
        // 切换到另一套受信任的文件名，不依赖历史资源前缀。
        value.addon[0] = "Example.addon64".into();
        value.validate()?;
        value.session.log = "example.ADDON64".into();
        assert!(value.validate().is_err());
        let mut value = read()?;
        value.session.cache = "../other".into();
        assert!(value.validate().is_err());
        let mut value = read()?;
        value.compiler.member = "other.dll".into();
        assert!(value.validate().is_err());
        let mut value = read()?;
        value.installer.id = value.native.id.clone();
        assert!(value.validate().is_err());
        Ok(())
    }
}
