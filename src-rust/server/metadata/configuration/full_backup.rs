//! 整文件恢复只读取固定本地备份槽；只有封印与公开投影能离开本模块。
use super::{
    Item, Ticket,
    observation::{Live, read_bytes},
    publication::Seal,
    value,
};
use crate::server::{
    config::{Scope, read_settings},
    filesystem::{FileIdentity, FileMark},
    metadata::{
        objects,
        plan::{ReadOnly, StageBudget, stale},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs::File, io};

// 来源单列于普通配置候选，因其获准发布所有备份字节而非合并几个字段。
pub(in crate::server::metadata) const SOURCE: &str = "fullBackup";
const LIVE: &str = "global.conf";
const BACKUP: &str = "global.bak";
// 选择同时绑定两个独立文件和父目录；同名备份或替代挂载均不能沿用旧选择。

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::metadata) struct Binding {
    parent: FileIdentity,
    before: Seal,
    backup: Seal,
}

// 可能含凭据的备份正文不进入比对结果，界面只得到首页业务字段。
pub(in crate::server::metadata) struct Candidate {
    pub binding: Binding,
    pub projection: Option<Value>,
}

impl Candidate {
    pub(super) fn inspect(root: &File, live: &Live) -> io::Result<Option<Self>> {
        let parent = FileMark::capture(root)?.identity;
        if !live.mark.ordinary_leaf() || live.mark.identity.2 != parent.2 {
            // 不给硬链接或独立挂载的原件生成移动许可。
            return Ok(None);
        }
        let Some((bytes, mark, _)) = read_bytes(root, BACKUP.as_ref())? else { return Ok(None) };
        if !mark.ordinary_leaf() || mark.identity.2 != parent.2 {
            return Ok(None);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| stale())?;
        let (fields, _) = read_settings(Scope::Global, text).map_err(|_| stale())?;
        Ok(Some(Self {
            binding: Binding { parent, before: Seal::from_bytes(live.mark.clone(), &live.bytes), backup: Seal::from_bytes(mark, &bytes) },
            projection: value(Scope::Global, &fields),
        }))
    }
}

impl Binding {
    // 选项见证绑定完整封印，对投影相同而正文不同的备份也会变化。
    pub fn witness(&self) -> io::Result<String> {
        Ok(objects::digest(&serde_json::to_vec(self)?))
    }

    fn check_original(&self, root: &File) -> io::Result<()> {
        if FileMark::capture(root)?.identity != self.parent
            || Seal::capture(root, LIVE.as_ref()).map_err(|_| stale())?.as_ref() != Some(&self.before)
        {
            return Err(stale());
        }
        Ok(())
    }

    fn check_backup(&self, root: &File) -> io::Result<()> {
        if Seal::capture(root, BACKUP.as_ref()).map_err(|_| stale())?.as_ref() != Some(&self.backup) {
            return Err(stale());
        }
        Ok(())
    }

    // 计划接纳候选时先核对活动原件，再核对可替换的固定备份。
    pub fn verify(&self, root: &File) -> io::Result<()> {
        self.check_original(root)?;
        self.check_backup(root)
    }

    // 容量按完整备份字节计，不使用可能基本为空的公开投影估算。
    pub fn preflight_write(&self, root: &File, budget: &mut StageBudget) -> io::Result<()> {
        ReadOnly::Config.check(root)?;
        let backup = super::raw_file(root, BACKUP.as_ref())?.ok_or_else(stale)?;
        budget.include_candidate(root, Some(backup.metadata()?.len()), false)
    }

    // 暂存从同一次备份读数复制原字节，不用解析后的投影重新编码。
    pub fn stage(&self, root: &File) -> io::Result<Ticket> {
        self.check_original(root)?;
        let (bytes, mark, _) = read_bytes(root, BACKUP.as_ref()).map_err(|_| stale())?.ok_or_else(stale)?;
        if Seal::from_bytes(mark, &bytes) != self.backup {
            return Err(stale());
        }
        Ticket::stage_bytes(root, Some(self.before.clone()), (Some(&bytes), None)).map_err(|error| ReadOnly::Config.classify(error))
    }

    pub fn published(&self, root: &File, item: &Item, ticket: &Ticket) -> io::Result<bool> {
        // 回读判断仍要绑定选择过的备份，不只认可同内容的公开后态。
        ticket.bind_whole(self.parent, &self.before, &self.backup)?;
        self.check_backup(root)?;
        ticket.published(root, item)
    }

    pub fn publish(&self, root: &File, (item, ticket): (&Item, &Ticket), authorize: impl Fn() -> io::Result<()>) -> io::Result<()> {
        ticket.bind_whole(self.parent, &self.before, &self.backup)?;
        // 发布中可能再次让出控制权；每次授权都要检查备份尚未被替换。
        ticket.publish_with(root, item, |parent| {
            self.check_backup(parent)?;
            authorize()
        })
    }
}
