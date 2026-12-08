//! 构建根目录 .version 声明的软件版本和发布说明，不读取随包资源清单。

use project_version::VERSION_FILE;
use semver::Version;
use serde::Deserialize;
use std::{ffi::OsStr, fs, io, path::Path};

#[path = "../../project_version.rs"]
mod project_version;

#[cfg(test)]
mod tests;

// 与版本检测页共用主项目的 JSON 文件；三类条目均允许为空数组。
#[derive(Deserialize)]
pub(crate) struct ReleaseMetadata {
    #[serde(deserialize_with = "project_version::deserialize_semver")]
    version: Version,
    added: Vec<String>,
    fixed: Vec<String>,
    removed: Vec<String>,
}

impl ReleaseMetadata {
    // 只在整份说明通过验证后写出；工作流继续使用本包 OUT_DIR 中的 Markdown。
    pub(crate) fn emit(&self, out: &Path) -> io::Result<()> {
        let body = self.markdown()?;
        write_file(&out.join("release-notes.md"), &body)?;
        println!("cargo:rustc-env=SSMT4_VERSION={}", self.version);
        Ok(())
    }

    fn markdown(&self) -> io::Result<String> {
        let mut body = String::new();
        // 分组次序不依赖 JSON 键的排列，组内保留作者填写的条目次序。
        for (heading, entries) in [("## 新增\n\n", &self.added), ("## 修复\n\n", &self.fixed), ("## 移除\n\n", &self.removed)] {
            if entries.is_empty() {
                continue;
            }
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(heading);
            for entry in entries {
                append_entry(&mut body, entry)?;
            }
        }
        if body.is_empty() {
            return Err(invalid(format!("{VERSION_FILE} 至少需要一条更新说明")));
        }
        Ok(body)
    }
}

fn append_entry(body: &mut String, entry: &str) -> io::Result<()> {
    if entry.trim().is_empty() {
        return Err(invalid(format!("{VERSION_FILE} 的更新说明条目不能为空白")));
    }
    // 续行仍属于同一条 Markdown 列表项，不把内嵌换行误当成另一项。
    let mut prefix = "- ";
    for line in entry.lines() {
        body.push_str(prefix);
        body.push_str(line);
        body.push('\n');
        prefix = "  ";
    }
    Ok(())
}

/// 两种打包方式都只用标签核对同一份项目元数据。
pub(crate) fn read_release(root: &Path, release_tag: Option<&OsStr>, local_tag: Option<&OsStr>) -> io::Result<ReleaseMetadata> {
    if release_tag.is_some() && local_tag.is_some() {
        return Err(invalid("不能同时设置 SSMT4_RELEASE_TAG 和 SSMT4_LOCAL_PACKAGE_TAG".into()));
    }
    println!("cargo:rerun-if-changed={VERSION_FILE}");
    // 版本和说明必须来自同一次读取，不从分发的资源快照回退。
    let path = root.join(VERSION_FILE);
    let bytes = fs::read(&path).map_err(|e| io::Error::new(e.kind(), format!("无法读取 {}：{e}", path.display())))?;
    let release: ReleaseMetadata = project_version::decode(&path, &bytes)?;
    // 标签逐字匹配，不能像语义版本排序那样忽略构建元数据。
    if let Some(tag) = release_tag.or(local_tag) {
        let expected = format!("v{}", release.version);
        if tag != OsStr::new(&expected) {
            return Err(invalid(format!("发布标签应为 {expected}，实际为 {tag:?}")));
        }
    }
    Ok(release)
}

// 保留系统 I/O 错误类型，同时指出未写入的输出路径。
fn write_file(path: &Path, contents: &str) -> io::Result<()> {
    let written = fs::write(path, contents);
    written.map_err(|error| io::Error::new(error.kind(), format!("无法写入 {}：{error}", path.display())))
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
