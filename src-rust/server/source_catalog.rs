//! 运维来源随独立资源仓库分发。用户活动目录里的同名配置优先，每次操作重新读取。

use super::filesystem::{UserDirs, descriptor, open_child, write_at};
use super::metadata::{self, resources};
use super::resource_updater::Store;
use serde::de::DeserializeOwned;
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use url::Url;

const LIMIT: u64 = 1024 * 1024;
// 缺少分发配置时仍可编辑一份空清单，不推测上游地址。
const EMPTY: &[u8] = b"version = 1\nsources = []\n";
const FOLDER: &str = "SSMT4-Linux";
const NAME: &str = "sources.toml";

pub(super) struct Catalog {
    // 路径用于显示和打开编辑器，解析始终使用同次读取的内容。
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut options = File::options();
    // 链接和管道不能充当本地来源文件。
    let options = options.read(true);
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("更新源配置必须是普通文件"));
    }
    // 读取中增长的文件也受同一字节预算约束。
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("更新源配置超过 1 MiB"));
    }
    Ok(Some(bytes))
}

// 两个工作树入口固定目录后再打开叶文件；权限错误不能被当作可选文件缺失。
fn worktree_bytes(folder: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    match super::filesystem::open_existing(folder) {
        Ok(directory) => read_optional(&descriptor(&directory).join(name)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// 从已选开发资源目录的父目录读取项目版本，不访问资源仓库的发布源清单。
pub(super) fn worktree_version_file(resources: &Path) -> io::Result<(PathBuf, Vec<u8>)> {
    let project = resources.parent().expect("开发资源目录有项目父目录");
    let name = crate::project_version::VERSION_FILE;
    let path = project.join(name);
    // 同活动目录一样拒绝父目录和文件链接，不向生产副本回退。
    let bytes = worktree_bytes(project, name)
        .and_then(|read| read.ok_or_else(|| io::ErrorKind::NotFound.into()))
        .map_err(|e| io::Error::new(e.kind(), format!("读取工作树版本失败 {}：{e}", path.display())))?;
    Ok((path, bytes))
}

pub(super) fn worktree_program_sources(resources: &Path) -> io::Result<Catalog> {
    let folder = resources.join(FOLDER);
    // 显式联网也只读取选定的工作树，不回退到当前目录或安装副本。
    let bytes = worktree_bytes(&folder, NAME)?;
    Ok(Catalog { path: folder.join(NAME), bytes: bytes.unwrap_or_else(|| EMPTY.to_vec()) })
}

/// 程序发布源有独立的配置目录。浏览器只可申请编辑当前助手实际使用的配置。
pub(super) fn program_sources(edit: bool) -> io::Result<Catalog> {
    let dirs = UserDirs::current()?;
    // 配置副本与资源重建共用根锁；未就绪时不在空目录中创建程序发布源。
    let store = Store::for_user()?;
    let path = dirs.data_dir().join("resource").join(FOLDER).join(NAME);
    let Some(directory) = program_directory(store.root_directory(), edit)? else {
        return Ok(Catalog { path, bytes: initial_program_sources()? });
    };
    directory.lock()?;
    let file = descriptor(&directory).join(NAME);
    if let Some(bytes) = read_optional(&file)? {
        return Ok(Catalog { path, bytes });
    }
    let bytes = initial_program_sources()?;
    if edit {
        publish(&directory, &file, &bytes)?;
    }
    Ok(Catalog { path, bytes })
}

// 浏览列表时目录缺失只读分发文件；用户明确编辑时才在活动卷创建目录。
fn program_directory(resource: &File, edit: bool) -> io::Result<Option<File>> {
    if edit {
        return open_child(resource, Path::new(FOLDER)).map(Some);
    }
    match super::resource_updater::disk::Disk::open_directory(resource, FOLDER) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn publish(directory: &File, path: &Path, bytes: &[u8]) -> io::Result<()> {
    // 先让固定库见到拟保存的投影；目录仍锁定时回读，避免把别人稍后的编辑误签为本次写入。
    let change = if metadata::initialized()? {
        let value = resources::program_value(bytes)?;
        metadata::prepare_change((resources::PROGRAM, "program"), None, Some(&value))?
    } else {
        None
    };
    write_at(directory, OsStr::new(NAME), |file| file.write_all(bytes))?;
    let Some(id) = change else { return Ok(()) };
    read_optional(path)
        .and_then(|read| read.map(|bytes| resources::program_value(&bytes)).transpose())
        .and_then(|actual| metadata::finish(Some(id), actual.as_ref()))
        .map_err(metadata::unprotected)
}

fn initial_program_sources() -> io::Result<Vec<u8>> {
    // 独立资源树是唯一分发来源；缺失时只创建可供用户编辑的空清单。
    Ok(read_optional(&Path::new("resource").join(FOLDER).join(NAME))?.unwrap_or_else(|| EMPTY.to_vec()))
}

#[derive(serde::Deserialize)]
struct List<T> {
    sources: Vec<T>,
}

pub(super) fn validate_program(bytes: &[u8]) -> io::Result<()> {
    let table: toml::Table = toml::from_slice(bytes).map_err(io::Error::other)?;
    let version = table.get("version").ok_or_else(|| io::Error::other("缺少程序来源版本"))?;
    // 整数 1 是旧版清单格式；字符串标记发布源配置的版本，不代表软件版本。
    let supported = match version {
        toml::Value::Integer(1) => true,
        toml::Value::String(text) => semver::Version::parse(text).is_ok(),
        _ => false,
    };
    if !supported {
        return Err(io::Error::other("不支持的程序来源版本"));
    }
    let sources: List<super::version_check::Source> = table.try_into().map_err(io::Error::other)?;
    for source in sources.sources {
        source.validate()?;
    }
    Ok(())
}

impl Catalog {
    pub(super) fn parse<T: DeserializeOwned>(&self) -> io::Result<T> {
        // 路径随解析错误返回，多个磁盘或用户覆盖并存时也能直接定位原件。
        toml::from_slice(&self.bytes).map_err(|e| io::Error::other(format!("更新源配置无效 {}：{e}", self.path.display())))
    }

    pub fn entries<T: DeserializeOwned>(&self) -> io::Result<Vec<T>> {
        Ok(self.parse::<List<T>>()?.sources)
    }
}

/// 来源可跨托管平台，协议和账号约束对提交、文件和发布页一视同仁。
pub(super) fn https(address: &str) -> io::Result<Url> {
    let url = Url::parse(address).map_err(io::Error::other)?;
    if url.scheme() != "https" || !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return Err(io::Error::other("更新源地址必须使用无账号信息的 HTTPS URL"));
    }
    Ok(url)
}
