//! 类别锁串行分配路径。只有账本能证明两个不同身份之间存在名称冲突时才使用后缀。

use super::{Row, installation, projection};
use crate::server::proton::{kind::Kind, layout, library::read_receipt};
use rusqlite::{Connection, OptionalExtension, params};
use rustix::fs::{AtFlags, statat};
use rustix::io::Errno;
use std::{fs::File, io};

/// 查询借用同一个连接，类别锁保证来源改名检查与版本占用检查之间不被另一安装打断。
pub(super) struct Site<'a> {
    pub db: &'a Connection,
    pub kind: Kind,
}

impl Site<'_> {
    // 相同来源改过显示名时，复用仍在账本中的已冻结目录；不要求当前上游配置可读。
    fn previous(&self, source: &str) -> io::Result<Option<String>> {
        let sql = "SELECT family_dir FROM managed_installations WHERE kind=?1 AND family_id=?2 LIMIT 1";
        let name: Option<String> = self
            .db
            .query_row(sql, params![self.kind.directory(), source], crate::server::database::first_column)
            .optional()
            .map_err(io::Error::other)?;
        if name.as_deref().is_some_and(|value| !layout::frozen(value)) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "登记的家族目录无效"));
        }
        Ok(name)
    }

    // NULL 来源不证明两个身份不同；
    // 这样的旧记录本身不能触发限定后缀。
    // 查询只考虑同一组件类别，其他库的目录名互不占用。
    fn occupied_by_other_source(&self, name: &str, source: &str) -> io::Result<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM managed_installations WHERE kind=?1 AND family_dir=?2 AND family_id!=?3)";
        let found = self.db.query_row(sql, params![self.kind.directory(), name, source], crate::server::database::first_column);
        found.map_err(io::Error::other)
    }

    pub(super) fn family(&self, display: &str, source: Option<&str>) -> io::Result<String> {
        let Some(id) = source else {
            return layout::component(display, None);
        };
        if let Some(prior) = self.previous(id)? {
            return Ok(prior);
        }
        let plain = layout::component(display, None)?;
        if !self.occupied_by_other_source(&plain, id)? {
            return Ok(plain);
        }
        let qualified = layout::component(display, Some(id))?;
        // 限长摘要虽然极少碰撞，却也不能靠反复试名或借用另一来源的目录消解。
        if self.occupied_by_other_source(&qualified, id)? {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "限定后的家族目录已被其他来源占用"));
        }
        Ok(qualified)
    }

    // 显示名可以重复，实际占用关系由类别和冻结的两级目录确定。
    fn occupant(&self, family: &str, version: &str) -> io::Result<Option<Row>> {
        let sql = projection!("SELECT ", " FROM managed_installations WHERE kind=?1 AND family_dir=?2 AND version_dir=?3");
        self.db.query_row(sql, params![self.kind.directory(), family, version], installation).optional().map_err(io::Error::other)
    }

    pub(super) fn version(&self, family: (&File, &str), release: (&str, &str)) -> io::Result<String> {
        let (display, id) = release;
        let plain = layout::component(display, None)?;
        let Some(occupant) = self.occupant(family.1, &plain)? else {
            return vacant(family.0, plain);
        };
        // 已有同标签附件必须是有收据的受管对象；不能用一条过时登记掩盖人工替换或缺盘。
        let existing = layout::open_dir(family.0, &plain)?;
        let receipt = read_receipt(self.kind, &existing)?;
        if occupant.version != display || !occupant.matches(&receipt) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "已占用版本目录与预计登记不符"));
        }
        // 带附件号的备用目录仍须空闲，已有文件时把冲突留给调用方。
        vacant(family.0, layout::component(display, Some(id))?)
    }
}

/// 悬空链接也占用具体版本名；意图落库后重命名仍使用 NOREPLACE，抵御外部竞争。
pub(super) fn vacant(family: &File, version: String) -> io::Result<String> {
    match statat(family, version.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(version),
        Err(error) => Err(error.into()),
        Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("同名版本目录已存在：{version}"))),
    }
}
