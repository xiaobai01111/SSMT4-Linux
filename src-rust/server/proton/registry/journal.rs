//! 每类只有一个未结操作。类别锁串行写者；
//! 固定缓存目录，原子替换并同步日志后才移动版本树。

use super::{Kind, Row, conflict, layout};
use crate::server::{
    filesystem::{UserDirs, open_existing},
    task_cache,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

// 缓存记录不能随意移到另一类别或另一 cache 根再重放，尤其是包含删除授权的记录。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record<T> {
    kind: Kind,
    cache: [u8; 16],
    row: T,
}

pub(super) fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::Proton => "proton-installation.json",
        Kind::Dxvk => "dxvk-installation.json",
        Kind::Vkd3d => "vkd3d-installation.json",
    }
}

fn removal_token(name: &str) -> bool {
    name.strip_prefix(".remove-").is_some_and(|suffix| suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_alphanumeric()))
}
impl Row {
    fn valid_intent(&self) -> bool {
        // 将互斥阶段表示为封闭组合；
        // 移除凭据不允许在普通发布或旧版迁入时残留。
        let proofs = (self.remove_token.as_deref(), self.object_id, self.staging_id);
        self.valid()
            && match (self.state.as_str(), self.detached, proofs) {
                ("removing", _, (Some(token), Some(source), Some(stage))) => source != stage && removal_token(token),
                ("publishing", false, (None, None, None)) => self.install_job.is_some_and(|id| id > 0) && self.package_type == "binary",
                ("migrating", false, (None, Some(_), None)) => true,
                _ => false,
            }
    }
}

// 只有明确的 ENOENT 才表示没有待办，
// 拒绝把损坏的 JSON、挂载别名或链接解释成空缓存。
fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

fn existing(data: &Path) -> io::Result<File> {
    task_cache::local_child(&task_cache::open_business_path(data)?, OsStr::new("cache"))
}

// task_cache 先固定文件并核实普通文件类型及链接数，此处再解码业务所有权。
pub(in crate::server::proton) fn read_intent(dir: &File, kind: Kind) -> io::Result<Option<Row>> {
    inspect(dir, kind).map(|entry| entry.map(|(_, row)| row))
}

pub(super) fn inspect(dir: &File, kind: Kind) -> io::Result<Option<(File, Row)>> {
    let Some(file) = task_cache::open_record(dir, name(kind).as_ref())? else {
        return Ok(None);
    };
    let record: Record<Row> = serde_json::from_reader(BufReader::new(&file))?;
    if record.kind != kind || record.cache != layout::identity(dir)? || !record.row.valid_intent() {
        return Err(conflict());
    }
    Ok(Some((file, record.row)))
}

/// 检查迁移计划传入的旧卷，绝不在布局锁内解析当前配置、创建缓存或修正原日志。
pub(crate) fn check_relocation(data: &Path) -> io::Result<()> {
    let Some(dir) = optional(existing(data))? else {
        return Ok(());
    };
    for kind in [Kind::Proton, Kind::Dxvk, Kind::Vkd3d] {
        if let Some(row) = read_intent(&dir, kind)? {
            return Err(io::Error::other(format!("请先在原主目录恢复组件操作：{}/{}", kind.directory(), row.id)));
        }
    }
    Ok(())
}

pub(super) fn current(kind: Kind) -> io::Result<Option<Row>> {
    let data = UserDirs::current()?.data_dir();
    // 查询可查看离线前的登记；只进入真实缓存的写者才要求活动根授权。
    let cache = open_existing(&data).and_then(|root| task_cache::local_child(&root, OsStr::new("cache")));
    match optional(cache)? {
        Some(cache) => read_intent(&cache, kind),
        None => Ok(None),
    }
}

/// 句柄限定写入位置；绝对路径仅用来发现移除或更名的活动缓存根。
pub(super) struct Journal {
    dir: File,
    data: PathBuf,
    kind: Kind,
}

impl Journal {
    pub(super) fn existing(kind: Kind) -> io::Result<Option<Self>> {
        let data = UserDirs::current()?.data_dir();
        Ok(optional(existing(&data))?.map(|dir| Self { dir, data, kind }))
    }

    /// 返回固定目录与当时的快照，调用者能在同一目录内按原值释放日志。
    pub(super) fn pending(kind: Kind) -> io::Result<Option<(Self, Row)>> {
        let Some(journal) = Self::existing(kind)? else {
            return Ok(None);
        };
        Ok(journal.load()?.map(|row| (journal, row)))
    }

    pub(super) fn for_write(kind: Kind) -> io::Result<Self> {
        let dirs = UserDirs::current()?;
        let dir = task_cache::child(&dirs.open_data_dir()?, OsStr::new("cache"))?;
        Ok(Self { dir, data: dirs.data_dir(), kind })
    }

    fn attached(&self) -> io::Result<()> {
        // 不能在缓存名已被外部替换时继续推进旧目录中的意图。
        if layout::identity(&self.dir)? != layout::identity(&existing(&self.data)?)? {
            return Err(conflict());
        }
        Ok(())
    }

    pub(super) fn load(&self) -> io::Result<Option<Row>> {
        read_intent(&self.dir, self.kind)
    }

    pub(super) fn require(&self, prior: Option<&Row>) -> io::Result<()> {
        self.attached()?;
        if self.load()?.as_ref() != prior {
            return Err(conflict());
        }
        Ok(())
    }

    // 不从仅含 release_id 的请求推断状态。
    // 每次推进都核对上一快照，避免替换日志借用隔离权。
    pub(super) fn save(&self, prior: Option<&Row>, row: &Row) -> io::Result<()> {
        if !row.valid_intent() {
            return Err(conflict());
        }
        self.require(prior)?;
        let record = Record { kind: self.kind, cache: layout::identity(&self.dir)?, row };
        task_cache::save(&self.dir, name(self.kind).as_ref(), &record)?;
        self.attached()
    }

    /// unlink 是业务提交后的最后一步；
    /// 后续同步失败仍可根据持久行安全重放。
    pub(super) fn clear(&self, row: &Row) -> io::Result<()> {
        self.require(Some(row))?;
        task_cache::remove_at(&self.dir, name(self.kind))?;
        self.attached()
    }
}
