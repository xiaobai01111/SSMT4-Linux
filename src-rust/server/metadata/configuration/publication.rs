//! 原件移到同卷私有目录后才无覆盖发布。三个文件位置共同证明进度，不以路径为空推断可以继续。
use super::{
    Item,
    files::pin_file,
    observation::{Live, read_fields},
    raw_file,
    restore::target,
    scope,
};
use crate::server::{
    config::Scope,
    filesystem::{FileIdentity, FileMark, descriptor, valid_token, write_new_at},
    metadata::{
        objects::digest,
        plan::{ReadOnly, stale},
    },
    task_cache::local_child,
};
use rustix::fs::{RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{File, Permissions},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
};

const PREFIX: &str = ".ssmt4-recovery-";
// 名称用作固定归档槽，不由恢复对象或用户字段决定。
const NEW: &str = "candidate";

// 移动前要核对完整印记，移动后使用允许改名引起的印记变化进行比较。
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Seal {
    mark: FileMark,
    digest: String,
}

impl Seal {
    pub(super) fn from_bytes(mark: FileMark, bytes: &[u8]) -> Self {
        Self { mark, digest: digest(bytes) }
    }

    pub(super) fn capture(parent: &File, name: &OsStr) -> io::Result<Option<Self>> {
        let Some(mut file) = raw_file(parent, name)? else { return Ok(None) };
        let mark = FileMark::capture(&file)?;
        if !mark.ordinary_leaf() {
            return Err(stale());
        }
        let mut hash = Sha256::new();
        crate::checksum::update(&mut file, &mut hash)?;
        // 摘要必须仍属于原目录项；读期间被替换的不再授予权限。
        if pin_file(parent, name)?.as_ref().map(FileMark::capture).transpose()?.as_ref() != Some(&mark) {
            return Err(stale());
        }
        Ok(Some(Self { mark, digest: crate::checksum::hex(hash.finalize()) }))
    }

    fn matches(expected: &Option<Self>, actual: &Option<Self>) -> bool {
        // 缺失是显式前态或后态，不能与任一存在的 inode 匹配。
        match (expected, actual) {
            (Some(a), Some(b)) => a.mark.after_rename(&b.mark) && a.digest == b.digest,
            (None, None) => true,
            _ => false,
        }
    }
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::metadata) struct Ticket {
    token: String,
    parent: FileIdentity,
    archive: FileIdentity,
    before: Option<Seal>,
    after: Option<Seal>,
    // 省略也可能代表旧游戏票据，当时尚未确认只恢复公开字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    game_source: Option<bool>,
}

#[derive(PartialEq)]
enum Phase {
    Ready,
    Held,
    Published,
}

// 所有路径均相对于已固定的父目录或私有归档目录，不在两步之间重新定位。
struct Site {
    parent: File,
    name: String,
    archive: File,
}

impl Ticket {
    pub(super) fn stage(parent: &File, scope: Scope<'_>, (before, text): (Option<Live>, Option<&str>)) -> io::Result<Self> {
        // 只在游戏配置中保留公开字段恢复的确认语义。
        let game_source = match scope {
            Scope::Game(_) => before.as_ref().map(Live::is_corrupted),
            Scope::Global => None,
        };
        Self::stage_bytes(parent, before.map(|live| Seal::from_bytes(live.mark, &live.bytes)), (text.map(str::as_bytes), game_source))
    }

    pub(super) fn stage_bytes(
        parent: &File,
        before: Option<Seal>,
        (bytes, game_source): (Option<&[u8]>, Option<bool>),
    ) -> io::Result<Self> {
        if before.as_ref().is_some_and(|seal| !seal.mark.ordinary_leaf()) {
            return Err(stale());
        }
        // 暂存与原件同卷，且候选可能包含从现场合并的凭据。
        let dir = tempfile::Builder::new()
            .prefix(PREFIX)
            .rand_bytes(16)
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(descriptor(parent))?;
        let name = dir.path().file_name().ok_or_else(stale)?;
        let token = name.to_str().and_then(|s| s.strip_prefix(PREFIX)).ok_or_else(stale)?.to_owned();
        let archive = local_child(parent, name)?;
        // 删除后态没有候选文件；暂存目录本身仍必须可供移动和同步。
        if let Some(bytes) = bytes {
            write_new_at(&archive, NEW.as_ref(), |f| f.write_all(bytes))?;
        }
        let parent_id = FileMark::capture(parent)?.identity;
        let archive_id = FileMark::capture(&archive)?.identity;
        let after = Seal::capture(&archive, NEW.as_ref())?;
        let ticket = Self { token, parent: parent_id, archive: archive_id, before, after, game_source };
        // 票据交给协调者之前先持久化候选和归档目录名。
        archive.sync_all()?;
        parent.sync_all()?;
        drop(dir.keep());
        Ok(ticket)
    }

    pub(super) fn bind_whole(&self, parent: FileIdentity, before: &Seal, backup: &Seal) -> io::Result<()> {
        // 整文件票据没有游戏确认位，候选摘要必须等于选定备份。
        (self.parent == parent
            && self.before.as_ref() == Some(before)
            && self.after.as_ref().is_some_and(|staged| staged.digest == backup.digest)
            && self.game_source.is_none())
        .then_some(())
        .ok_or_else(stale)
    }

    pub(in crate::server::metadata) fn private_fields_unverified(&self) -> bool {
        self.game_source == Some(true)
    }

    fn locate(&self, root: &File, scope: Scope<'_>) -> io::Result<Site> {
        if !valid_token(&self.token) {
            return Err(stale());
        }
        // 先验证存档文件名形状，再在活动配置父目录内解析。
        let (parent, name) = target(root, scope, false)?.ok_or_else(stale)?;
        let archive = local_child(&parent, OsStr::new(&format!("{PREFIX}{}", self.token)))?;
        // 拒绝同名新目录，也拒绝私有归档变为共享目录。
        if FileMark::capture(&parent)?.identity != self.parent
            || FileMark::capture(&archive)?.identity != self.archive
            || archive.metadata()?.permissions().mode() & 0o077 != 0
        {
            return Err(stale());
        }
        Ok(Site { parent, name, archive })
    }

    fn phase(&self, site: &Site, scope: Scope<'_>) -> io::Result<Phase> {
        let name = OsStr::new(&site.name);
        // 三处文件都以相同标准封印；任何一处读错都不推断成缺失。
        let (live, held, staged) =
            (Seal::capture(&site.parent, name)?, Seal::capture(&site.archive, name)?, Seal::capture(&site.archive, NEW.as_ref())?);
        let phase = self.sealed_phase((&live, &held, &staged))?;
        self.check_legacy_source(site, scope, &phase)?;
        Ok(phase)
    }

    fn sealed_phase(&self, (live, held, staged): (&Option<Seal>, &Option<Seal>, &Option<Seal>)) -> io::Result<Phase> {
        // 当三个位置均为空时，已完成优先于准备态。
        if staged.is_none() && Seal::matches(&self.after, live) && Seal::matches(&self.before, held) {
            return Ok(Phase::Published);
        }
        if !Seal::matches(&self.after, staged) {
            return Err(stale());
        }
        self.pending_phase(live, held)
    }

    // 准备态要求原始印记完全一致；已保全状态接受改名导致的时间戳变化。
    fn pending_phase(&self, live: &Option<Seal>, held: &Option<Seal>) -> io::Result<Phase> {
        if held.is_none() && &self.before == live {
            return Ok(Phase::Ready);
        }
        if live.is_none() && Seal::matches(&self.before, held) {
            return Ok(Phase::Held);
        }
        Err(stale())
    }

    // 旧游戏票据没有公开字段确认，只有其原件仍可解析才有权续跑。
    fn check_legacy_source(&self, site: &Site, scope: Scope<'_>, phase: &Phase) -> io::Result<()> {
        if matches!(scope, Scope::Game(_)) && self.before.is_some() && self.game_source.is_none() {
            let original = if *phase == Phase::Ready { &site.parent } else { &site.archive };
            if !matches!(read_fields(original, site.name.as_ref(), scope), Ok(Some(_))) {
                return Err(stale());
            }
        }
        Ok(())
    }

    pub(in crate::server::metadata) fn published(&self, root: &File, item: &Item) -> io::Result<bool> {
        let scope = scope(item)?;
        let site = self.locate(root, scope)?;
        self.phase(&site, scope).map(|phase| phase == Phase::Published)
    }

    // 普通恢复没有额外来源，但仍走同一条有补偿的文件发布路径。
    pub(super) fn publish(&self, root: &File, item: &Item) -> io::Result<()> {
        self.publish_with(root, item, |_| Ok(()))
    }

    pub(super) fn publish_with(&self, root: &File, item: &Item, authorize: impl Fn(&File) -> io::Result<()>) -> io::Result<()> {
        let scope = scope(item)?;
        let site = self.locate(root, scope)?;
        let phase = self.phase(&site, scope)?;
        authorize(&site.parent)?;
        let read_only = super::read_only(item);
        if phase == Phase::Ready && self.before.is_some() {
            self.hold_original(&site, read_only, &authorize)?;
        }
        // 已发布只补同步；删除无需从私有目录移出候选。
        if phase != Phase::Published && self.after.is_some() {
            renameat_with(&site.archive, NEW, &site.parent, site.name.as_str(), RenameFlags::NOREPLACE)
                .map_err(|error| read_only.classify(error.into()))?;
        }
        site.archive.sync_all()?;
        site.parent.sync_all()?;
        // 最后按活动路径再定位，验证目前公开的是这张票据的候选。
        self.published(root, item)?.then_some(()).ok_or_else(stale)
    }

    fn hold_original(&self, site: &Site, read_only: ReadOnly, authorize: &impl Fn(&File) -> io::Result<()>) -> io::Result<()> {
        let Site { parent, name, archive } = site;
        let name = OsStr::new(name);
        renameat_with(parent, name, archive, name, RenameFlags::NOREPLACE).map_err(|error| read_only.classify(error.into()))?;
        // 外部编辑器仍可能在改名之前换掉原件；核对移走的正是预期文件。
        let moved = Seal::capture(archive, name).and_then(|seal| Seal::matches(&self.before, &seal).then_some(()).ok_or_else(stale));
        let ready = moved.and_then(|()| {
            archive.sync_all()?;
            parent.sync_all()?;
            authorize(parent)
        });
        let Err(error) = ready else { return Ok(()) };
        // 取消或复核失败时原样退回，且不覆盖后来占据原名的文件。
        renameat_with(archive, name, parent, name, RenameFlags::NOREPLACE)?;
        archive.sync_all()?;
        parent.sync_all()?;
        Err(error)
    }
}
