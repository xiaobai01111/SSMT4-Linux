//! 外部标记认证卷和 inode；索引内的旧设备字段只在这个已认证的卷内解释。
use super::{invalid, sql};
use crate::server::filesystem::volume;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{fs::File, io, ops::Deref, os::unix::fs::MetadataExt};
use uuid::Uuid;

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Marker {
    version: u32,
    pub id: String,
    // 第一项保留对象表使用的登记编号，不是新版标记对当前设备号的预测。
    directory: (u64, u64),
    index: (u64, u64),
    // 旧标记没有稳定卷见证；缺少该字段时仍须由旧版认证规则核对设备。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume: Option<String>,
}

fn identity(file: &File) -> io::Result<(u64, u64)> {
    let stat = file.metadata()?;
    Ok((stat.dev(), stat.ino()))
}

impl Marker {
    pub fn new(dir: &File, index: &File) -> io::Result<Self> {
        Ok(Self {
            version: 2,
            id: Uuid::new_v4().to_string(),
            directory: identity(dir)?,
            index: identity(index)?,
            volume: Some(volume::identify(dir)?),
        })
    }

    pub fn legacy(&self) -> bool {
        self.version == 1 && self.volume.is_none()
    }

    // 此值仍是旧登记号；调用方须先确认目录、索引与稳定卷，不能用它单独认领卷。
    pub(super) fn registered_device(&self) -> u64 {
        self.directory.0
    }

    pub fn upgrade(mut self, dir: &File) -> io::Result<Self> {
        // 保留原设备字段作为对象登记的卷内编号；升级只需原子发布这一份标记。
        self.volume = Some(volume::identify(dir)?);
        self.version = 2;
        Ok(self)
    }

    // 目录和索引均须是原 inode，且仍在同一卷；不能重绑挂入的索引副本。
    fn verify_inodes(&self, dir: &File, index: &File) -> io::Result<u64> {
        let (device, inode) = identity(dir)?;
        if inode != self.directory.1 || identity(index)? != (device, self.index.1) || self.index.0 != self.directory.0 {
            return Err(invalid("恢复库目录或索引已被替换，或不在同一卷上"));
        }
        Ok(device)
    }

    // attested 只表示调用方已核对独立见证，目录和索引 inode 仍须由本入口校验。
    pub fn verify(&self, dir: &File, index: &File, attested: bool) -> io::Result<()> {
        let device = self.verify_inodes(dir, index)?;
        match (self.version, &self.volume) {
            (2, Some(expected)) if *expected == volume::identify(dir)? => Ok(()),
            (2, Some(_)) => Err(invalid("恢复库不在已登记的原卷上")),
            (1, None) if device == self.directory.0 || attested => Ok(()),
            (1, None) => Err(invalid("旧恢复库设备号已改变；请核实原卷 UUID，退出启动器后执行 ui-metadata migrate-volume <原卷 UUID>")),
            _ => Err(invalid("恢复库标识版本不受支持")),
        }
    }

    pub fn objects(&self, dir: &File, objects: File) -> io::Result<ObjectDirectory> {
        ObjectDirectory::bind(objects, dir.metadata()?.dev(), self.directory.0)
    }

    // UUID 是库而非卷的身份；索引里只能有这一份身份，不能取多条记录中的第一条。
    pub fn check_protocol(&self, db: &Connection) -> io::Result<()> {
        let protocol = "SELECT id FROM identity WHERE (SELECT user_version FROM pragma_user_version)=1
             AND (SELECT application_id FROM pragma_application_id)=1397576756 AND (SELECT count(*) FROM identity)=1";
        let id: String = db.query_row(protocol, [], |row| row.get(0)).map_err(sql)?;
        if id != self.id {
            return Err(invalid("恢复库身份不符"));
        }
        Ok(())
    }
}

// 对象目录用同一卷的登记编号解释索引，保证写入的新对象和升级前的旧对象可以共存。
pub(super) struct ObjectDirectory {
    directory: File,
    mounted: u64,
    registered: u64,
}

impl ObjectDirectory {
    pub fn bind(directory: File, mounted: u64, registered: u64) -> io::Result<Self> {
        if directory.metadata()?.dev() != mounted {
            return Err(invalid("恢复对象目录不在恢复库所在卷上"));
        }
        Ok(Self { directory, mounted, registered })
    }

    pub fn identity(&self, file: &File) -> io::Result<(i64, i64)> {
        let stat = file.metadata()?;
        // 卷已由外部标记认证；实时设备号只用于拒绝跨卷挂载的叶文件，不跨启动比较。
        if stat.dev() != self.mounted {
            return Err(invalid("恢复对象不在恢复库所在卷上"));
        }
        Ok((self.registered as i64, stat.ino() as i64))
    }

    #[cfg(test)]
    pub fn temporary(path: &std::path::Path) -> io::Result<Self> {
        let dir = File::open(path)?;
        let device = dir.metadata()?.dev();
        Self::bind(dir, device, device)
    }
}

// 目录锁、同步和只读摘要检查沿用同一个已固定的文件描述符。
impl Deref for ObjectDirectory {
    type Target = File;
    fn deref(&self) -> &File {
        &self.directory
    }
}
