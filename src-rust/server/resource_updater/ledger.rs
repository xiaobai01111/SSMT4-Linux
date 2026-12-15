//! 本地账本版本来自实际活动清单。发布历史中保留的子项也须通过版本核对。

use super::{
    disk::Disk,
    invalid,
    manifest::{self, INDEX},
};
use crate::server::resource_version::ResourceVersion;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server) struct Ledger {
    // 这个字段只表示本地账本结构，resources 记录各清单的发布版本。
    schema_version: i64,
    resources: BTreeMap<String, ResourceVersion>,
}

fn key(path: &str) -> io::Result<&str> {
    // 总索引也有一条记录，但其目录名不能被远程登记为子项。
    if path == INDEX {
        return Ok("resource");
    }
    manifest::child_id(path)
}

impl Ledger {
    pub fn new(index: ResourceVersion) -> Self {
        Self { schema_version: 1, resources: BTreeMap::from([("resource".into(), index)]) }
    }

    pub(super) fn worktree(disk: &Disk) -> io::Result<Self> {
        // 工作树版本来自正在编辑的清单，不读取或生成安装账本。
        let read =
            |path: &str| disk.read_bytes(path)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("资源工作树缺少 {path}")));
        let index = manifest::Index::from_bytes(&read(INDEX)?)?;
        let mut ledger = Self::new(index.version);
        let files = match index.files {
            Some(files) => files,
            None => disk.manifests()?,
        };
        for path in files {
            let bytes = read(&path)?;
            let version = manifest::validate_local(&path, &bytes).map_err(|error| invalid(format!("{path}：{error}")))?;
            ledger.set_version(&path, version)?;
        }
        Ok(ledger)
    }

    // 报告使用独立副本，避免发布普通清单时把运行索引当作独立文件写进旧账本。
    pub(super) fn with_runtime(&self, version: Option<ResourceVersion>) -> Self {
        let mut report = self.clone();
        if let Some(version) = version {
            report.resources.insert(super::runtime::ID.into(), version);
        }
        report
    }

    pub(super) fn resources(&self) -> &BTreeMap<String, ResourceVersion> {
        &self.resources
    }

    pub fn entries(&self) -> impl Iterator<Item = (String, ResourceVersion)> + '_ {
        self.resources.iter().map(|(id, version)| (format!("{id}/sources.toml"), *version))
    }

    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        // 与远程清单相同的上限也适用于用户直接编辑的账本。
        manifest::check_size(bytes)?;
        let ledger: Self = toml::from_slice(bytes).map_err(|e| invalid(format!("package.toml 损坏：{e}")))?;
        if ledger.schema_version != 1 || !ledger.resources.contains_key("resource") {
            return Err(invalid("package.toml 的格式版本无效或缺少 resource 条目"));
        }
        for id in ledger.resources.keys() {
            // 校验每个本地键，避免恢复时将任意数据库或文件名当作写入目标。
            key(&format!("{id}/sources.toml"))?;
        }
        Ok(ledger)
    }

    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        // BTreeMap 维持稳定顺序，序列化不依赖哈希遍历或远程文件排版。
        let bytes = toml::to_string(self).map_err(invalid)?.into_bytes();
        manifest::check_size(&bytes)?;
        Ok(bytes)
    }

    pub fn version(&self, path: &str) -> io::Result<Option<ResourceVersion>> {
        let entry = self.resources.get(key(path)?);
        Ok(entry.copied())
    }

    pub fn set_version(&mut self, path: &str, version: ResourceVersion) -> io::Result<()> {
        self.resources.insert(key(path)?.to_owned(), version);
        Ok(())
    }

    pub fn covers(&self, index: manifest::Index, disk: &Disk) -> io::Result<()> {
        // 自动索引以实际活动清单核对账本，恢复和首次启动使用相同规则。
        let files = match index.files {
            Some(files) => files,
            None => disk.manifests()?,
        };
        // 已退出索引的条目可保留；当前索引登记的每条路径必须有本地版本。
        for path in files {
            if self.version(&path)?.is_none() {
                return Err(invalid(format!("package.toml 缺少总索引登记的 {path}")));
            }
        }
        Ok(())
    }

    pub fn verify_except(&self, disk: &Disk, excluded: &str) -> io::Result<()> {
        // 正在恢复的一项由事务单独核对旧值和新值，其他项必须完全一致。
        for (id, expected) in &self.resources {
            let path = format!("{id}/sources.toml");
            if path != excluded {
                self.checked_bytes(disk, &path, *expected)?;
            }
        }
        Ok(())
    }

    pub fn checked_bytes(&self, disk: &Disk, path: &str, expected: ResourceVersion) -> io::Result<Vec<u8>> {
        // 返回通过校验的同一份字节，业务查询与缓存指纹共用快照。
        let bytes = disk.read_bytes(path)?.ok_or_else(|| invalid(format!("已登记的 {path} 缺失")))?;
        let actual = manifest::validate_local(path, &bytes).map_err(|e| invalid(format!("{path}：{e}")))?;
        // 外部修改只有在有未完成事务时才具备恢复证据。
        if actual != expected {
            return Err(invalid(format!("{path} 版本不一致，package.toml 为 {expected}，活动文件为 {actual}")));
        }
        Ok(bytes)
    }
}
