//! 保存、预览和启动共用启动字段及宿主保留变量规则。

pub(super) use crate::server::migoto::MigotoMode;
use serde::Deserialize;
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Deserialize, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Launch {
    // 所有路径都保留原始拼写，在线时由启动器再解析真实路径。
    pub executable: PathBuf,
    pub cwd: PathBuf,
    pub args: String,
    pub prefix: PathBuf,
    pub pre_script: PathBuf,
    pub post_script: PathBuf,
    // 旧档案的兼容模式来自模板；明确选择后才约束普通直启。
    pub force_renderer: bool,
    pub migoto_enabled: bool,
    pub migoto_mode: MigotoMode,
    env: Vec<Variable>,
}

#[derive(Default, Deserialize, PartialEq, serde::Serialize)]
#[serde(default)]
pub(super) struct Variable {
    key: String,
    value: String,
}

pub(super) struct Options {
    pub launch: Launch,
}

// 编辑器、预览和启动都使用同一份已验证模板，缺少必填字段时拒绝加载。
pub(super) fn template() -> io::Result<&'static Value> {
    static MODEL: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    if let Some(value) = MODEL.get() {
        return Ok(value);
    }
    let model: Value = crate::distribution::runtime("gameProfileDefaults.toml")?;
    let launch = Launch::deserialize(&model["launch"]).map_err(|e| io::Error::other(format!("启动模板无效：{e}")))?;
    if !model["info"].is_object() || launch.migoto_enabled || launch.force_renderer {
        return Err(io::Error::other("游戏模板不能默认启用加载器或固定渲染模式。"));
    }
    launch.validate()?;
    Ok(MODEL.get_or_init(|| model))
}

impl Options {
    pub(super) fn new(profile: &Value) -> io::Result<Self> {
        let saved = profile.as_object().ok_or_else(|| io::Error::other("启动档案必须是对象。"))?;
        // 模板加载失败应保留资源路径；玩家字段不匹配时只返回可操作的错误类别。
        let default = &template()?["launch"];
        let fields = super::runtime::fill(default, saved.get("launch"))
            .map_err(|error| io::Error::new(error.kind(), "启动配置字段类型或选项无效。"))?;
        // serde 错误可能包含配置里的原始值，不回显玩家填写的参数。
        let launch = Launch::deserialize(&fields).map_err(|e| io::Error::new(io::Error::from(e).kind(), "启动配置字段类型或选项无效。"))?;
        Ok(Self { launch })
    }
}

impl Launch {
    pub(super) fn relative_executable(&self) -> Option<&str> {
        let path = self.executable.to_str()?;
        (!path.is_empty() && self.executable.is_relative()).then_some(path)
    }

    pub(super) fn validate(&self) -> io::Result<()> {
        self.validate_paths()?;
        // 传给 argv 的文本允许空格和换行，其中不能包含系统调用的终止符。
        if self.args.contains('\0') {
            return Err(io::Error::other("启动参数不能包含 NUL 字符。"));
        }
        // 空行不传给进程；其余环境变量需符合操作系统的键值格式。
        self.env.iter().filter(|row| !row.key.is_empty()).try_for_each(Variable::validate)
    }

    fn validate_paths(&self) -> io::Result<()> {
        // 保存允许文件离线或尚未安装；真正启动时再检查存在性和执行权限。
        if let Some(entry) = self.relative_executable() {
            crate::server::game_install::manifest::validate_import_path(entry)?;
        } else if !abs_or_empty(&self.executable) {
            return Err(io::Error::other("主程序路径无效。"));
        }
        // 仅主程序以游戏根为基准，脚本、工作目录和前缀仍需绝对路径。
        for (path, label) in
            [(&self.cwd, "工作目录"), (&self.prefix, "前缀目录"), (&self.pre_script, "启动前脚本"), (&self.post_script, "启动后脚本")]
        {
            if !abs_or_empty(path) {
                return Err(io::Error::other(format!("{label}需要使用有效的绝对路径。")));
            }
        }
        Ok(())
    }
}

pub(super) fn abs_or_empty(path: &Path) -> bool {
    // 不展开环境变量或波浪号，空路径作为是否使用安装默认值的标记。
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.is_empty() || (path.is_absolute() && !bytes.contains(&0))
}

impl Variable {
    fn validate(&self) -> io::Result<()> {
        // 变量名只有首字符和后续字符的数字规则不同。
        let mut key = self.key.bytes();
        // 空值合法；同名键的顺序保存在原 JSON 中，由启动链路应用。
        let first = key.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
        if !first || !key.all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(io::Error::other("环境变量名须以英文字母或下划线开头，且只能包含英文字母、数字和下划线。"));
        }
        // 保留键由宿主安全边界和可信运行声明共同确定，声明损坏时禁止跳过检查。
        if super::runtime::reserved_variable(&self.key)? {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "自定义环境变量包含无效或保留的名称，或包含无效的值。"));
        }
        if self.value.contains('\0') {
            return Err(io::Error::other("环境变量值不能包含 NUL 字符。"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{MigotoMode, Options};
    use serde_json::json;

    #[test]
    fn migoto_mode_defaults_only_when_omitted() -> std::io::Result<()> {
        let old = Options::new(&json!({"launch":{"migotoEnabled":true}}))?;
        assert!(old.launch.migoto_mode == MigotoMode::try_from("dx11".to_owned()).unwrap());
        for (value, mode) in [
            ("dx12", MigotoMode::try_from("dx12".to_owned()).unwrap()),
            ("zzmidx12", MigotoMode::try_from("zzmidx12".to_owned()).unwrap()),
            ("wwmi-dx12", MigotoMode::try_from("wwmi-dx12".to_owned()).unwrap()),
        ] {
            let selected = Options::new(&json!({"launch":{"migotoMode":value}}))?;
            assert!(selected.launch.migoto_mode == mode);
        }
        // 拼写错误不能把明确选择改为默认的 DX11。
        for mode in [json!("DX12"), json!("ZZMIDX12"), json!("wwmi-dx12-rt"), json!("efmi-vulkan"), json!("auto"), json!(null), json!(12)] {
            assert!(Options::new(&json!({"launch":{"migotoMode":mode}})).is_err());
        }
        Ok(())
    }
}
