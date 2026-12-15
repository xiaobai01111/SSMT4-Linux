//! 模式是持久化的运行协议；下载来源与显示名称可独立变化。

use super::MigotoMode;
mod pins;
use super::registry::DependencyKind;
use super::{Importer, local_mods::ModWorkspace};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct Capability {
    // 支持一种模式不等于它的依赖已下载、部署或通过预检。
    pub(super) mode: MigotoMode,
    workspace: ModWorkspace,
    dependencies: Vec<Dependency>,
}

// 资源角色是界面使用的键。来源、版本和摘要均来自本次已校验的游戏映射。
#[derive(Serialize)]
struct Dependency {
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

impl Dependency {
    fn source(role: &'static str, source: &str) -> Self {
        Self { role, source: Some(source.into()), version: None, size: None, sha256: None }
    }

    fn release(role: &'static str, version: Option<&str>, archive: Option<Archive>) -> Self {
        let (source, size, sha256) = archive.map_or((None, None, None), |pin| (Some(pin.source.into()), Some(pin.size), Some(pin.sha256)));
        Self { role, source, version: version.map(str::to_owned), size, sha256 }
    }
}

// 只向页面传递可核对本地收据的附件摘要。DLL 与 INI 摘要仍在后端声明中。
#[derive(Serialize)]
struct Archive {
    source: &'static str,
    size: u64,
    sha256: String,
}

impl Archive {
    fn new(source: &'static str, size: u64, digest: &[u8; 32]) -> Self {
        Self { source, size, sha256: crate::checksum::hex(digest) }
    }
}

impl Importer {
    // 设置与启动按同一顺序读取，不能将用户上一次选择当作有效授权。
    pub(crate) fn capabilities(&self) -> Vec<Capability> {
        MigotoMode::all()
            .filter(|mode| self.supports(*mode))
            .filter_map(|mode| {
                let dependencies = self.dependencies(mode)?;
                Some(Capability { mode, workspace: mode.workspace(), dependencies })
            })
            .collect()
    }

    // 加载器和游戏各自有权缩小适用范围，取两份许可的交集。
    fn supports(&self, mode: MigotoMode) -> bool {
        mode.definition().importers.as_ref().is_none_or(|ids| ids.contains(&self.id))
            && self.loaders.as_ref().is_none_or(|modes| modes.contains(&mode))
    }

    fn dependencies(&self, mode: MigotoMode) -> Option<Vec<Dependency>> {
        // 可选组件只在游戏映射声明时解析。固定组件缺少凭据就不能参与当前模式。
        let compiler_omitted = self.overtone.as_ref().is_some_and(|item| item.compiler.is_none());
        mode.definition()
            .dependencies
            .iter()
            .filter(|spec| !(spec.kind == DependencyKind::Compiler && compiler_omitted))
            .map(|spec| self.dependency(mode, &spec.role, spec.kind))
            .collect()
    }

    // 这里分派的是证据类型。界面使用清单中的角色，部署继续检查各自的签名和摘要。
    fn dependency(&self, mode: MigotoMode, role: &'static str, kind: DependencyKind) -> Option<Dependency> {
        match kind {
            DependencyKind::LoaderLibrary => Some(Dependency::source(role, &mode.definition().source)),
            DependencyKind::Core => Some(Dependency::source(role, &self.id)),
            _ => pins::resolve(self, mode, (role, kind)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::{Value, json};

    #[test]
    fn shared_protocol_keys_match_storage_and_deployment() -> anyhow::Result<()> {
        // JS 负责输入和草稿，Rust 负责落盘。两侧必须接受相同键并归入相同管线。
        let modes: Value = crate::distribution::runtime("loaders.toml")?;
        let layouts: Value = crate::distribution::runtime("modWorkspaces.toml")?;
        assert_eq!(modes.as_object().unwrap().len(), MigotoMode::all().count());
        for mode in MigotoMode::all() {
            let value = json!(mode);
            assert_eq!(value, mode.folder());
            assert_eq!(MigotoMode::deserialize(&value)?, mode);
            let workspace = mode.workspace();
            // 启用、禁用和着色器目录都由工作区声明决定，不能根据一项推导另外两项。
            let layout = workspace.layout()?;
            assert_eq!(modes[mode.folder()]["workspace"], workspace.key());
            assert_eq!(layouts[workspace.key()]["mods"], layout.mods);
            assert_eq!(layouts[workspace.key()]["disabled"], layout.disabled);
            assert_eq!(layouts[workspace.key()]["shaders"], layout.shaders);
        }
        // 未知模式和非字符串均须拒绝，不得把损坏的选择改为 DX11。
        for invalid in [json!(""), json!({"dx11":null}), json!(["dx12"]), json!("unknown"), Value::Null] {
            assert!(ModWorkspace::deserialize(&invalid).is_err());
            assert!(MigotoMode::deserialize(invalid).is_err());
        }
        Ok(())
    }
}
