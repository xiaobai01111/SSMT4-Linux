//! 配置卷上的每叶日志先于改名提交。持有目录锁，失败的旧日志不会挡住不同编号的登记。

use super::{Anchor, Release, identity, optional};
use crate::server::{
    filesystem::{FileIdentity, FileMark, UserDirs, open_existing, valid_token},
    task_cache,
};
use rustix::fs::Dir;
use serde::{Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    fs::{File, TryLockError},
    io::{self, Read},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::Duration,
};

const DIRECTORY: &str = "cache-release";
// 有界日志允许路径为任意 Unix 字节，也限制受损记录的读取预算。
const LIMIT: u64 = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::cache_management) struct Target {
    // 路径用原始字节编码，不能把无效 UTF-8 转成会指向其他对象的显示名。
    root: Vec<u8>,
    // 活动数据根和其缓存目录共享祖先，但一个可被独立换绑。
    data: FileIdentity,
    cache: FileIdentity,
    path: Vec<u8>,
    parent: FileIdentity,
    // 原印记始终为隔离前的身份。每次重放阶段另外保存改名后的印记。
    pub stamp: FileMark,
    pub(in crate::server::cache_management::release) authority: Authority,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Authority {
    // 原业务标签、任务和键来自锁内复核。恢复只还原文件，不把这份日志当成删除许可。
    pub source: String,
    pub task: Option<i64>,
    pub key: String,
    retention: Duration,
    retained: bool,
}

impl Target {
    pub(super) fn authorized(request: &Release<'_>, parent: FileIdentity, stamp: FileMark) -> Self {
        // 原保留窗口与是否允许手动释放一并登记，后续清理仍需重新取得业务决定。
        let claim = &request.expected.claim;
        let anchor = &request.anchor;
        Self {
            root: path_bytes(&anchor.root),
            data: anchor.data,
            cache: anchor.cache,
            path: path_bytes(&request.expected.path),
            parent,
            stamp,
            authority: Authority {
                source: claim.owner.source.name().into(),
                task: claim.owner.task,
                key: claim.key.clone(),
                retention: request.retention,
                retained: request.allow_retained,
            },
        }
    }

    pub(super) fn parent(&self) -> FileIdentity {
        self.parent
    }

    pub(super) fn path(&self) -> PathBuf {
        // 恢复接触的目标必须与首次登记路径逐字节相同，名称不能作为用户输入再次提交。
        path_from_bytes(&self.path)
    }

    pub(super) fn root(&self) -> PathBuf {
        path_from_bytes(&self.root)
    }

    pub(super) fn open_parent(&self) -> io::Result<File> {
        // 先验证当前生效布局，再打开独立下载卷上的原父。路径本身不提供权限。
        let root = Anchor::current(&self.root())?;
        if root.data != self.data || root.cache != self.cache {
            return Err(invalid("原数据根或缓存挂载已经变化"));
        }
        let leaf = self.path();
        let path = leaf.parent().ok_or_else(|| invalid("隔离凭据缺少业务父目录"))?;
        if !leaf.is_absolute() {
            return Err(invalid("隔离凭据需要绝对路径"));
        }
        let parent = if self.authority.source == "logs" { open_existing(path)? } else { task_cache::open_business_path(path)? };
        // 失败后不尝试在路径缺失位置重建空目录，也不回退到数据卷上任何同名对象。
        if identity(&parent)? != self.parent {
            return Err(invalid("原业务父目录或挂载已经变化"));
        }
        Ok(parent)
    }
}

fn path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}
fn path_from_bytes(path: &[u8]) -> PathBuf {
    OsString::from_vec(path.to_vec()).into()
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "phase", deny_unknown_fields)]
pub(super) enum State {
    // Prepared 是首次改名许可。正文还未移入时，仅清空该次登记。
    Prepared,
    // 源名已经移动，且隔离印记经过核对和目录同步。正文缺失时可以补结账。
    Isolated { leaf: FileMark },
    // 归还操作也有单独的先写日志屏障。此阶段正文可在隔离区或已经回到原名。
    Restoring { leaf: FileMark },
    // 资源候选可能仍需重新绑定业务印记，结清前保留这次归还的实测结果。
    Restored { leaf: FileMark },
    // 这两个终态只撤下空隔离目录和原日志，不再接触原名。
    Committed,
    Aborted,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    // 版本号与阶段 tag 明确区分结构变化。陌生格式一律不负责重放。
    pub version: u8,
    pub target: Target,
    pub isolation: FileIdentity,
    pub state: State,
}

impl Record {
    fn valid(&self) -> bool {
        // 后半程印记只能来自已记录的原叶，阶段和同名临时对象不能相互赋权。
        let moved = match &self.state {
            State::Isolated { leaf } | State::Restoring { leaf } | State::Restored { leaf } => self.target.stamp.after_rename(leaf),
            _ => true,
        };
        self.version == 1 && self.target.stamp.ordinary_leaf() && moved
    }
}

pub(in crate::server::cache_management) struct Journal {
    // 配置路径只用于重开比对。所有日志读写仍以这两个长期持有的句柄为准。
    path: PathBuf,
    config: File,
    directory: File,
}

fn lock_private(directory: &File) -> io::Result<()> {
    // 日志含调用者的原路径，仅允许当前用户读取或维护。
    if directory.metadata()?.mode() & 0o077 != 0 {
        return Err(invalid("缓存隔离日志目录不是私有目录"));
    }
    directory.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, "缓存隔离日志正在使用"),
        TryLockError::Error(error) => error,
    })
}

impl Journal {
    pub(in crate::server::cache_management) fn writer() -> io::Result<Self> {
        Self::current(true)?.ok_or_else(|| invalid("没有可登记的缓存隔离日志区"))
    }

    pub(super) fn current(create: bool) -> io::Result<Option<Self>> {
        // 只有已授权的清理会创建日志区。升级安装初次扫描保持原目录状态。
        let dirs = UserDirs::current()?;
        let path = dirs.config_dir();
        if !create {
            let observed = optional(open_existing(&path))?
                .map(|dir| optional(task_cache::local_child(&dir, DIRECTORY.as_ref())))
                .transpose()?
                .flatten();
            if observed.is_none() {
                return Ok(None);
            }
        }
        let config = dirs.open_config_root()?;
        let name = OsStr::new(DIRECTORY);
        let opened = if create { task_cache::child(&config, name) } else { task_cache::local_child(&config, name) };
        let Some(directory) = optional(opened)? else {
            return Ok(None);
        };
        lock_private(&directory)?;
        let journal = Self { path, config, directory };
        // 若配置名已被换下，直接放弃，不在脱离活动布局的目录登记新动作。
        journal.attached()?;
        Ok(Some(journal))
    }

    pub(super) fn attached(&self) -> io::Result<()> {
        // 目录持锁只能约束协作宿主。名称复核补充发现外部移动或替换。
        let active = open_existing(&self.path)?;
        let named = task_cache::local_child(&active, OsStr::new(DIRECTORY))?;
        if identity(&active)? != identity(&self.config)? || identity(&named)? != identity(&self.directory)? {
            return Err(invalid("缓存隔离日志位置已变化"));
        }
        Ok(())
    }

    pub(super) fn tokens(&self) -> io::Result<Vec<String>> {
        // 原子写入留下的无主临时文件没有动作编号，跳过且不擅自回收。
        let mut result = Vec::new();
        for child in Dir::read_from(&self.directory)? {
            let child = child?;
            let token = child.file_name().to_str().ok().and_then(|name| name.strip_suffix(".json"));
            if let Some(token) = token.filter(|s| valid_token(s)) {
                result.push(token.to_owned());
            }
        }
        result.sort_unstable();
        Ok(result)
    }

    pub(super) fn load(&self, token: &str) -> io::Result<Option<Record>> {
        // 固定的记录描述符保证解析和文件检查属于同一个原记录。
        let name = marker(token);
        let Some(file) = task_cache::open_record(&self.directory, OsStr::new(&name))? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(invalid("缓存隔离日志超长"));
        }
        let record: Record = serde_json::from_slice(&bytes)?;
        if !record.valid() {
            return Err(invalid("缓存隔离日志版本或文件印记无效"));
        }
        Ok(Some(record))
    }

    pub(super) fn save(&self, token: &str, record: &Record) -> io::Result<()> {
        self.attached()?;
        // 文本过大在移动正文前就应被拒绝，以免写出下次启动无法重放的记录。
        let bytes = record_bytes(record)?;
        use std::io::Write;
        // 首次登记不覆盖同号事务；各工人只推进自己已独占登记的编号。
        let write = |file: &mut File| file.write_all(&bytes);
        let name = marker(token);
        let name = OsStr::new(&name);
        if record.state == State::Prepared {
            crate::server::filesystem::write_new_at(&self.directory, name, write)
        } else {
            crate::server::filesystem::write_at(&self.directory, name, write)
        }
    }

    pub(super) fn save_batch<'a>(&self, data_volume: &File, records: impl Iterator<Item = (&'a str, &'a Record)>) -> io::Result<()> {
        self.attached()?;
        let staged = records
            .map(|(token, record)| {
                let file = crate::server::filesystem::stage_metadata(&self.directory, &record_bytes(record)?)?;
                Ok((token, record.state == State::Prepared, file))
            })
            .collect::<io::Result<Vec<_>>>()?;
        if staged.is_empty() {
            return Ok(());
        }
        // 正文必须先持久化，随后发布的阶段才不会覆盖已有的有效回执。
        if data_volume.metadata()?.dev() != self.directory.metadata()?.dev() {
            // 跨卷先提交隔离目录的变化；同卷由下一个屏障一起提交。
            rustix::fs::syncfs(data_volume)?;
        }
        rustix::fs::syncfs(&self.directory)?;
        for (token, initial, file) in staged {
            crate::server::filesystem::publish_metadata((&self.directory, OsStr::new(&marker(token))), file, initial)?;
        }
        self.barrier()
    }

    pub(super) fn barrier(&self) -> io::Result<()> {
        self.directory.sync_all()
    }

    pub(super) fn erase_deferred(&self, token: &str, expected: &Record) -> io::Result<()> {
        self.check_record(token, expected)?;
        Ok(rustix::fs::unlinkat(&self.directory, marker(token), rustix::fs::AtFlags::empty())?)
    }

    pub(super) fn check_record(&self, token: &str, expected: &Record) -> io::Result<()> {
        self.attached()?;
        if self.load(token)?.as_ref() != Some(expected) {
            return Err(invalid("缓存隔离日志已变化"));
        }
        Ok(())
    }

    pub(super) fn erase(&self, token: &str, expected: &Record) -> io::Result<()> {
        self.check_record(token, expected)?;
        // 最后同步配置卷日志删除。若这一幕退出，只会再次看到没有正文的终态。
        task_cache::remove_at(&self.directory, &marker(token))
    }
}

fn record_bytes(record: &Record) -> io::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(record)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("缓存隔离日志超长"));
    }
    Ok(bytes)
}

fn marker(token: &str) -> String {
    format!("{token}.json")
}

pub(super) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
