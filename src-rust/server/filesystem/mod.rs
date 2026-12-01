//! App 通过这里获取用户目录。查询路径本身不会在磁盘上留下目录。

mod cleanup;
mod conditional;
pub(crate) use conditional::{Isolation, leaf_mark, valid_token};
mod file_mark;
pub(crate) use file_mark::{FileIdentity, FileMark, mount_id};
mod io;
pub(crate) mod locations;
mod path;
mod space;
mod symlink;
mod user_dir;

pub(crate) use cleanup::{clear_directory, remove_held_dir};
pub(crate) use io::{publish_metadata, stage_metadata, write_at, write_new_at};
pub(crate) use user_dir::open_child;
pub(crate) use user_dir::{open_existing, storage_base, user_home};

pub(crate) const LAUNCHER_INSTALLERS: &str = "launcher-installers";

use std::{
    fs::File,
    io::Result as IoResult,
    os::fd::AsRawFd,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// 只为本进程仍持有的句柄生成 procfs 路径，调用者须让句柄活到操作结束。
pub(crate) fn descriptor(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

pub(crate) fn fixed_logs_path() -> IoResult<PathBuf> {
    Ok(user_dir::logs_path(&storage_base()?))
}

/// 日志不读取活动数据布局；查看历史不会创建任何目录。
pub(crate) fn open_fixed_logs_dir(create: bool) -> IoResult<File> {
    open_fixed_logs(create).map(|(_, _, logs)| logs)
}

// 清理需要一并记录固定日志目录和从中打开它的父目录身份。
pub(crate) fn open_fixed_logs(create: bool) -> IoResult<(PathBuf, File, File)> {
    let path = fixed_logs_path()?;
    let parent = path.parent().expect("固定日志目录位于默认数据根下");
    let open = if create { user_dir::ensure_directory } else { open_existing };
    let data = open(parent)?;
    check_log_directory(&data)?;
    let logs = if create {
        user_dir::open_child(&data, Path::new(user_dir::LOGS))?
    } else {
        user_dir::open_existing_child(&data, Path::new(user_dir::LOGS))?
    };
    check_log_directory(&logs)?;
    Ok((path, data, logs))
}

fn check_log_directory(dir: &File) -> IoResult<()> {
    let info = dir.metadata()?;
    if info.uid() != rustix::process::geteuid().as_raw() || info.mode() & 0o022 != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "日志目录所有者或权限无效"));
    }
    Ok(())
}

/// 文件操作绑定打开的根目录；显示用的绝对路径不能充当后续访问的授权。
pub(crate) struct Root {
    directory: File,
    path: PathBuf,
}

/// lexical 是纯组件规范化结果，exists 则来自对原始路径的内核查询。
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ResolvedPath {
    pub(crate) lexical: PathBuf,
    pub(crate) exists: bool,
}

/// 字节数取自同一次查询。普通用户可用的部分已经扣除文件系统保留块。
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Space {
    pub(crate) total_bytes: u64,
    pub(crate) available_bytes: u64,
}

impl Space {
    /// 快照只用于判断需求，不预留空间，后续写入仍须处理实际的 I/O 错误。
    pub(crate) fn has_enough_space(&self, required_bytes: u64) -> bool {
        required_bytes <= self.available_bytes
    }
}

#[cfg_attr(not(test), expect(dead_code, reason = "受限目录由调用者按需打开"))]
impl Root {
    /// 根必须是现存的绝对目录；根路径本身禁止经过符号链接。
    pub(crate) fn open_dir(root: &Path) -> IoResult<Self> {
        path::root(root)
    }

    /// 获取可同步的父目录句柄和原始文件名，供大文件在同卷暂存及发布。
    pub(crate) fn destination<'a>(&self, target: &'a Path) -> IoResult<(File, &'a std::ffi::OsStr)> {
        io::destination(self, target)
    }

    pub(crate) fn resolve_path(&self, target: &Path) -> IoResult<ResolvedPath> {
        path::resolve(self, target)
    }

    /// 返回普通文件的完整字节，目标在打开时由内核限制在根内。
    pub(crate) fn safe_read(&self, target: &Path) -> IoResult<Vec<u8>> {
        io::read_bytes(self, target)
    }

    /// 原子替换指定文件名；调用方提供已经存在的父目录。
    pub(crate) fn atomic_write(&self, target: &Path, bytes: &[u8]) -> IoResult<()> {
        io::write_bytes(self, target, bytes)
    }

    /// 返回链接原文；普通条目返回 None，悬空链接仍可读取。
    pub(crate) fn inspect_symlink(&self, target: &Path) -> IoResult<Option<PathBuf>> {
        symlink::inspect(self, target)
    }

    /// 返回根内现存目标的实际路径快照，后续读写仍应通过同一个 Root。
    pub(crate) fn resolve_symlink(&self, target: &Path) -> IoResult<PathBuf> {
        symlink::resolved(self, target)
    }

    /// 查询现存文件或目录；规划新文件时，可传入它所在的现存父目录。
    pub(crate) fn filesystem_space(&self, target: &Path) -> IoResult<Space> {
        space::query_space(self, target)
    }
}

/// 应用布局不代表系统 HOME；Steam 等外部工具仍独立定位用户主目录。
pub(crate) struct UserDirs {
    paths: locations::Paths,
}

impl UserDirs {
    /// 只读取当前环境自己的布局索引，开发桌面不会继承生产迁移计划。
    pub(crate) fn current() -> IoResult<Self> {
        Self::at(&storage_base()?)
    }

    fn at(base: &Path) -> IoResult<Self> {
        Ok(Self { paths: locations::active(base)? })
    }

    pub(crate) fn data_dir(&self) -> PathBuf {
        self.paths.data.clone()
    }

    /// 配置和数据库沿用同一层目录；返回此路径不隐含写权限。
    pub(crate) fn config_dir(&self) -> PathBuf {
        self.paths.config.clone()
    }

    /// 仅写入方调用。返回实际目录的句柄，可用于同步和跨进程加锁。
    pub(crate) fn open_data_dir(&self) -> IoResult<File> {
        if self.paths.logs.parent() == Some(self.paths.data.as_path()) {
            return user_dir::ensure_directory(&self.paths.data);
        }
        // 自定义磁盘被卸载后不能在原挂载路径下新建同名的空数据库。
        user_dir::open_existing(&self.paths.data)
    }

    /// 从已打开的数据根创建配置目录，路径选择到初始化期间沿用同一个锚点。
    pub(crate) fn open_config_dir(&self, data: &File) -> IoResult<File> {
        self.open_storage_child(data, user_dir::CONFIG, &self.paths.config)
    }

    fn open_storage_child(&self, data: &File, name: &str, path: &Path) -> IoResult<File> {
        if path == self.paths.data.join(name) {
            return user_dir::open_child(data, Path::new(name));
        }
        user_dir::open_existing(path)
    }
}

/// 返回临时目录所有者和受限句柄；测试结束前两者共享同一片隔离存储。
#[cfg(test)]
fn temp_root() -> IoResult<(tempfile::TempDir, Root)> {
    let temp = tempfile::tempdir()?;
    let root = Root::open_dir(temp.path())?;
    Ok((temp, root))
}
