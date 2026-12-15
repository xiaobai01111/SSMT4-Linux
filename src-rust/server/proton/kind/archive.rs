//! 两类归档共享资源身份，验证各自的运行资格与目录边界。

use super::validate::segment;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub(in crate::server::proton) enum Archive {
    // 只登记可执行单文件及证明完整安装所需的同级文件。
    Executable { entry: String, required: Vec<String>, version_file: Option<String> },
    // 运行库按允许的文件名和目录检查，源码包证据单独列出。
    WindowsLibraries { files: Vec<String>, architectures: Vec<String>, build: Option<String>, legacy_headers: Vec<Vec<String>> },
}

impl Archive {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Executable { entry, required, version_file } => {
                segment(entry) && required.iter().all(|item| segment(item)) && version_file.as_deref().is_none_or(segment)
            }
            Self::WindowsLibraries { files, architectures, build, legacy_headers } => {
                valid_libraries(files) && valid_layout(architectures, build.as_deref(), legacy_headers)
            }
        }
    }
}

// 运行库名须是单个 DLL 文件名，不能声明需要复制的任意文件。
fn valid_libraries(files: &[String]) -> bool {
    !files.is_empty() && files.iter().all(|item| segment(item) && item.to_ascii_lowercase().ends_with(".dll"))
}

// 架构目录与旧源码证据也受逐级路径边界约束。
fn valid_layout(architectures: &[String], build: Option<&str>, legacy_headers: &[Vec<String>]) -> bool {
    architectures.iter().all(|item| segment(item))
        && build.is_none_or(segment)
        && legacy_headers.iter().all(|path| !path.is_empty() && path.iter().all(|item| segment(item)))
}
