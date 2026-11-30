//! 发布元数据来自独立仓库的固定 Git 对象，开发构建不需要该仓库。

use semver::Version;
use serde::Deserialize;
use std::{env, ffi::OsStr, fs, io, path::Path, process::Command};

#[cfg(test)]
mod tests;

const PIN: &str = "release-resource.rev";
const GIT_DIR: &str = "resource/.git";
const MANIFEST: &str = "SSMT4-Linux/sources.toml";

// 资源清单也定义运行时发布源；构建仅解析生成二进制与发布说明所需的字段。
#[derive(Deserialize)]
struct ReleaseManifest {
    version: String,
    #[serde(rename = "Release")]
    release: ReleaseSection,
}

// 保留清单中 Release.Notes 的大小写，避免从其他表误读说明。
#[derive(Deserialize)]
struct ReleaseSection {
    #[serde(rename = "Notes")]
    notes: ReleaseNotes,
}

#[derive(Deserialize)]
struct ReleaseNotes {
    body: String,
}

pub(crate) fn emit(root: &Path, out: &Path, tag: Option<&OsStr>) -> io::Result<()> {
    // 检出或对象库变化时重新校验；无需监视可能被本地编辑的资源工作树。
    println!("cargo:rerun-if-changed={PIN}");
    println!("cargo:rerun-if-changed={GIT_DIR}");
    println!("cargo:rerun-if-env-changed=SSMT4_RELEASE_TAG");
    let manifest = read_release(root, tag)?;
    // 工作流按 Cargo 报告的本包 OUT_DIR 取说明，版本则直接编入程序。
    write_file(&out.join("release-notes.md"), &manifest.release.notes.body)?;
    println!("cargo:rustc-env=SSMT4_VERSION={}", manifest.version);
    Ok(())
}

fn write_file(path: &Path, contents: &str) -> io::Result<()> {
    let written = fs::write(path, contents);
    written.map_err(|error| io::Error::new(error.kind(), format!("无法写入 {}：{error}", path.display())))
}

fn read_release(root: &Path, tag: Option<&OsStr>) -> io::Result<ReleaseManifest> {
    let pin = fs::read_to_string(root.join(PIN)).map_err(|error| io::Error::other(format!("无法读取 {PIN}：{error}")))?;
    let revision = parse_pin(&pin)?;
    let git_dir = root.join(GIT_DIR);
    // 比较完整对象 ID，排除指向提交的标签对象及非 SHA-1 仓库中的短引用。
    let commit = git_output(&git_dir, &["rev-parse", "--verify", "--end-of-options", &format!("{revision}^{{commit}}")])?;
    if commit.strip_suffix(b"\n") != Some(revision.as_bytes()) {
        return Err(invalid(format!("{PIN} 未直接指向提交：{revision}")));
    }
    // 路径相对于已验证的提交对象，不会解析工作树里的同名文件。
    let bytes = git_output(&git_dir, &["cat-file", "blob", &format!("{revision}:{MANIFEST}")])?;
    parse_manifest(&bytes, tag)
}

fn parse_pin(raw: &str) -> io::Result<&str> {
    // 接受常规的行尾换行，但非十六进制字符不能成为 Git 修订表达式的一部分。
    let pin = raw.strip_suffix('\n').unwrap_or(raw);
    if pin.len() == 40 && pin.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return Ok(pin);
    }
    Err(invalid(format!("{PIN} 必须包含完整的 40 位小写 Git 提交 SHA")))
}

fn git_command() -> Command {
    let mut git = Command::new("git");
    // 禁止外部 Git 变量改写对象来源，且不为缺失对象访问网络。
    git.env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .arg("--no-replace-objects");
    git
}

fn git_output(git_dir: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    // 显式指定 Git 目录，resource/ 未检出时不能回退查找主仓库。
    let output = git_command()
        .arg("--git-dir")
        .arg(git_dir)
        .args(args)
        .output()
        .map_err(|error| io::Error::other(format!("无法运行 Git：{error}")))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(io::Error::other(format!(
        "无法读取 {} 的固定快照（git {}）：{}",
        git_dir.display(),
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim_end(),
    )))
}

fn parse_manifest(bytes: &[u8], tag: Option<&OsStr>) -> io::Result<ReleaseManifest> {
    let manifest: ReleaseManifest = toml::from_slice(bytes).map_err(|error| invalid(format!("{MANIFEST} 无法解析：{error}")))?;
    // 语义版本解析只用于验证，发布标签与嵌入的版本沿用清单中的写法。
    let version = &manifest.version;
    if let Err(error) = Version::parse(version) {
        return Err(invalid(format!("{MANIFEST} 的 version {version:?} 不是严格 SemVer：{error}")));
    }
    // 说明只检查是否有正文，不删除 Markdown 的缩进或换行。
    if manifest.release.notes.body.trim().is_empty() {
        return Err(invalid(format!("{MANIFEST} 的 Release.Notes.body 不能为空")));
    }
    // 发布标签按字节比较，不能像语义版本排序那样忽略构建元数据。
    if let Some(tag) = tag
        && tag.as_encoded_bytes().strip_prefix(b"v") != Some(version.as_bytes())
    {
        return Err(invalid(format!("SSMT4_RELEASE_TAG 应为 v{version}，实际为 {tag:?}")));
    }
    Ok(manifest)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
