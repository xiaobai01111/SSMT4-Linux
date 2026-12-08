//! 原生端校验启动字段能否交给操作系统；参数解析交由共用的 Electron 启动链路。

pub(super) use crate::server::migoto::MigotoMode;
use serde::Deserialize;
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Launch {
    // 所有路径都保留原始拼写，在线时由启动器再解析真实路径。
    pub executable: PathBuf,
    pub cwd: PathBuf,
    args: String,
    pub prefix: PathBuf,
    pub pre_script: PathBuf,
    pub post_script: PathBuf,
    pub migoto_enabled: bool,
    pub migoto_mode: MigotoMode,
    env: Vec<Variable>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Variable {
    key: String,
    value: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Options {
    pub launch: Launch,
}

impl Options {
    pub(super) fn new(profile: &Value) -> io::Result<Self> {
        // serde 错误可能包含配置里的原始值，文件格式出错时区分类型但不回显内容。
        Self::deserialize(profile).map_err(|error| {
            let error = io::Error::from(error);
            io::Error::new(error.kind(), "启动配置字段类型或选项无效。")
        })
    }
}

impl Launch {
    pub(super) fn needs_worker_validation(&self) -> bool {
        // 只改资料或路径时无需启动参数解析器。
        !self.args.is_empty() || !self.env.is_empty()
    }

    pub(super) fn validate(&self) -> io::Result<()> {
        // 保存允许文件离线或尚未安装；真正启动时再检查存在性和执行权限。
        for (path, label) in [
            (&self.executable, "主程序"),
            (&self.cwd, "工作目录"),
            (&self.prefix, "前缀目录"),
            (&self.pre_script, "启动前脚本"),
            (&self.post_script, "启动后脚本"),
        ] {
            if !abs_or_empty(path) {
                return Err(io::Error::other(format!("{label}需要使用有效的绝对路径。")));
            }
        }
        // 传给 argv 的文本允许空格和换行，其中不能包含系统调用的终止符。
        if self.args.contains('\0') {
            return Err(io::Error::other("启动参数不能包含 NUL 字符。"));
        }
        // 空行不传给进程；其余环境变量需符合操作系统的键值格式。
        self.env.iter().filter(|row| !row.key.is_empty()).try_for_each(Variable::validate)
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
        assert!(old.launch.migoto_mode == MigotoMode::Dx11);
        for (value, mode) in [("dx12", MigotoMode::Dx12), ("zzmidx12", MigotoMode::Zzmidx12), ("wwmi-dx12", MigotoMode::WwmiDx12)] {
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
