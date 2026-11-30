//! 文件只能从原任务根经真实同卷目录重开。不能以新文件的名称或内容补发旧证明。
//! 盘点容许旧叶已被删除，但遇到仍在原名下的替代物必须拒绝。

use super::super::{Game, Usage, invalid, object_identity, release::local_parent, task_cache};
use crate::server::{
    cache_management::{Observation, Stamp},
    download::hash_span,
};
use rusqlite::{Row, Statement, params};
use std::{
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Component, Path},
};

// 只保存能跨重启核对的元数据；清理隔离事务改名会改变 ctime，但不应使原件永久失效。
#[derive(PartialEq)]
struct Fingerprint(i64, i64, i64, i64, i64);

impl Fingerprint {
    fn measure(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        let length = i64::try_from(meta.len()).map_err(io::Error::other)?;
        // 设备号和 inode 以同宽位模式进入 SQLite，不会拒绝无符号高位。
        Ok(Self(meta.dev() as i64, meta.ino() as i64, length, meta.mtime(), meta.mtime_nsec()))
    }
}

// 子传输使用排空前登记的子锁；展开向导则保留其原确认摘要。
pub(super) enum Origin<'a> {
    Member(i64),
    Setup(&'a [u8; 32]),
}

pub(super) struct Leaf<'a> {
    // 相对任务根保存，可随数据布局重定位展示；新 inode 不会获准删除。
    path: &'a Path,
    member: Option<i64>,
    base: [u8; 16],
    parent: [u8; 16],
    data: Fingerprint,
    // 原下载成员已由传输回执确权；展开的 setup 还要逐次验证内容摘要。
    setup_digest: Option<[u8; 32]>,
}

impl<'a> Leaf<'a> {
    pub(super) fn from_row(row: &'a Row<'_>) -> rusqlite::Result<Self> {
        // 借用游标行中的路径文本，不为每一件回执复制路径。
        let value = row.get_ref(0)?;
        let path = value.as_str().map_err(|error| rusqlite::Error::FromSqlConversionFailure(0, value.data_type(), Box::new(error)))?;
        let member = row.get(1)?;
        let base = row.get(2)?;
        let parent = row.get(3)?;
        let data = Fingerprint(row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?);
        let setup_digest = row.get(9)?;
        Ok(Self { path: Path::new(path), member, base, parent, data, setup_digest })
    }

    pub(super) fn save(
        insert: &mut Statement<'_>,
        (task, id): (&File, i64),
        (path, held, origin): (&Path, &File, Origin<'_>),
    ) -> io::Result<()> {
        let (base, parent) = directories(task, path)?;
        let pin = open_leaf(&parent, path)?.ok_or_else(invalid)?;
        // 原业务回调固定的文件必须还在同一路径；改名、改写和替代物都不归档。
        if Stamp::capture(held)? != Stamp::capture(&pin)? {
            return Err(invalid());
        }
        let Fingerprint(device, inode, length, seconds, nanos) = Fingerprint::measure(&pin)?;
        // 下载成员和展开向导的来源互斥，以各自对应的证明字段记账。
        let (member, digest) = match origin {
            Origin::Member(id) => (Some(id), None),
            Origin::Setup(sha) => (None, Some(sha.as_slice())),
        };
        // 单件写入失败由上层整组事务撤销，不能留下只有路径的半份证明。
        let inserted = insert.execute(params![
            id,
            path.to_str().ok_or_else(invalid)?,
            member,
            &base[..],
            &object_identity(&parent)?[..],
            device,
            inode,
            length,
            seconds,
            nanos,
            digest,
        ]);
        inserted.map(drop).map_err(io::Error::other)
    }

    pub(super) fn observe(&self, game: &Game, usage: Usage) -> io::Result<Option<Observation>> {
        self.pin(game, true)?.map(|(_, file)| self.observation(game, usage, &file)).transpose()
    }

    pub(super) fn verify(&self, game: &Game) -> io::Result<()> {
        // 清理组先验所有仍存在的叶；未被选中的坏叶也会阻止授权。
        if let Some((_, file)) = self.pin(game, true)? {
            self.check_setup(&file, &Stamp::capture(&file)?)?;
        }
        Ok(())
    }

    pub(super) fn pin_observation(&self, game: &Game, usage: Usage) -> io::Result<Option<(Observation, File, File)>> {
        // 只有成功固定原父目录后，选中叶的缺失才能视为已释放。
        let Some((parent, file)) = self.pin(game, false)? else {
            return Ok(None);
        };
        let found = self.observation(game, usage, &file)?;
        Ok(Some((found, parent, file)))
    }

    fn observation(&self, game: &Game, usage: Usage, file: &File) -> io::Result<Observation> {
        // 业务键保留真实传输编号，调用者据此选择对应分片锁。
        let path = game.path.join(self.path);
        let item = match self.member {
            Some(id) => game.observation((path, file), (format_args!("receipt-member-{id}"), usage)),
            None => game.observation((path, file), ("receipt-setup", usage)),
        }?;
        self.check_setup(file, &item.stamp)?;
        Ok(item)
    }

    fn pin(&self, game: &Game, scan: bool) -> io::Result<Option<(File, File)>> {
        // 盘点时缺失的兄弟无可回收；操作所选叶时仍须核对原父目录。
        let (base, parent) = match directories(&game.directory, self.path) {
            Err(error) if scan && error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        if base != self.base || object_identity(&parent)? != self.parent {
            return Err(invalid());
        }
        let Some(file) = open_leaf(&parent, self.path)? else {
            return Ok(None);
        };
        // 出具盘点结果前复核设备、inode、长度和修改时间，不能仅用叶名查找。
        if Fingerprint::measure(&file)? != self.data {
            return Err(invalid());
        }
        Ok(Some((parent, file)))
    }

    fn check_setup(&self, file: &File, stamp: &Stamp) -> io::Result<()> {
        let Some(digest) = &self.setup_digest else {
            return Ok(());
        };
        // 展开向导依旧按原逐件摘要复核，不把同目录其它未知文件升级成可删除对象。
        let length = self.data.2 as u64;
        let sha = hash_span(file, 0..length, &|| false)?;
        // 读出的摘要与随后可提交的对象来自同一未经写入的实例。
        if &sha != digest || Stamp::capture(file)? != *stamp {
            return Err(invalid());
        }
        Ok(())
    }
}

fn directories(task: &File, path: &Path) -> io::Result<([u8; 16], File)> {
    // 除最终父目录还固定介质根；把真正叶子移进一棵冒名的新树也不能继承旧绑定。
    let mut parts = path.components();
    let Some(Component::Normal(name)) = parts.next() else {
        return Err(invalid());
    };
    let base = task_cache::local_child(task, name)?;
    let identity = object_identity(&base)?;
    Ok((identity, local_parent(base, parts.as_path())?))
}

fn open_leaf(parent: &File, path: &Path) -> io::Result<Option<File>> {
    task_cache::open_record(parent, path.file_name().ok_or_else(invalid)?)
}
