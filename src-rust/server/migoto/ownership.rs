//! 每个模式的私有同卷记录固定发布目录；撤销前先复核，再移入记录旁隔离。

mod proof;
mod tree;

use super::{
    deployment::{kept, partial},
    invalid,
};
use crate::server::{
    filesystem::{FileMark, descriptor, remove_held_dir},
    game_launch::runtime,
    task_cache::{child, local_child, open_business_path},
};
use rustix::fs::{AtFlags, RenameFlags, renameat_with, unlinkat};
use serde_json::{Value, json};
use std::{
    fs::{File, Permissions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::Path,
};
use tree::{Marks, conflict, directory, identity, names, observe, optional, pinned};

// 隔离正文和单叶都保存在模式自己的同卷记录，不能与其他模式共用。
const CONTROL: &str = ".ssmt4-migoto-ownership-v1";
const BODY: &str = "body";
const LEAF: &str = "leaf-";
const READY: &str = "ready";

type Slot<'a> = (&'a File, &'a str);

// 目录检查比较打开的对象，而不是可以在操作间被换掉的路径。
fn same(left: &File, right: &File) -> io::Result<bool> {
    Ok(FileMark::capture(left)?.identity == FileMark::capture(right)?.identity)
}

fn private(dir: File) -> io::Result<File> {
    // 归属槽不得开放给其他用户写入；无权访问不能视为槽不存在。
    if dir.metadata()?.mode() & 0o077 != 0 {
        return Err(conflict());
    }
    Ok(dir)
}

fn control(parent: &File) -> io::Result<File> {
    private(local_child(parent, CONTROL.as_ref())?)
}

fn anchor((parent, name): Slot<'_>) -> io::Result<File> {
    private(local_child(&control(parent)?, name.as_ref())?)
}

pub(super) fn pending(parent: &File, name: &str) -> io::Result<bool> {
    // 空的私有槽可以复用，不必凭路径名删除历史或用户目录。
    optional(anchor((parent, name)))?.map_or(Ok(false), |dir| Ok(!names(&dir)?.is_empty()))
}

fn require_vacant((parent, name): Slot<'_>) -> io::Result<()> {
    if optional(pinned(parent, name))?.is_some() {
        return Err(invalid("请先取消当前模式已有的部署。"));
    }
    Ok(())
}

pub(super) fn stage(parent: &File, name: &str, build: impl FnOnce(&File) -> io::Result<()>) -> io::Result<()> {
    let slot = (parent, name);
    require_vacant(slot)?;
    if pending(parent, name).map_err(|_| kept())? {
        return Err(kept());
    }
    // 构建器只能看到私有正文，正式名字仍然不可见。
    let temp =
        tempfile::Builder::new().prefix(".deploy-").permissions(Permissions::from_mode(0o700)).tempdir_in(descriptor(parent))?.keep();
    let temp_name = temp.file_name().and_then(|name| name.to_str()).ok_or_else(conflict)?;
    let workspace = private(local_child(parent, temp_name.as_ref())?)?;
    let ready = child(&workspace, READY.as_ref())?;
    let result = build(&ready).and_then(|()| publish(slot, &workspace, &ready));
    // 正文发布后暂存区应为空。失败的非空正文保留，不认领未验证的文件。
    let cleanup = remove_stage((parent, temp_name), &workspace, &ready);
    complete_stage(result, cleanup, temp_name)
}

fn complete_stage(result: io::Result<()>, cleanup: io::Result<()>, temp_name: &str) -> io::Result<()> {
    // 已经分类的业务错误优先；否则保留构建失败和残留暂存位置两个诊断。
    match (result, cleanup) {
        (Ok(()), finished) => finished.map_err(|_| partial()),
        (Err(error), Err(_)) if crate::UiIssue::from_io(&error).is_none() => Err(invalid(format!("{error}；保留暂存目录 {temp_name}。"))),
        (Err(error), _) => Err(error),
    }
}

fn remove_stage((parent, name): Slot<'_>, workspace: &File, ready: &File) -> io::Result<()> {
    // 路径被换掉时不清理替代目录，连暂存目录也必须按原句柄核对。
    if !same(workspace, &local_child(parent, name.as_ref())?)? {
        return Err(conflict());
    }
    if optional(pinned(workspace, READY))?.is_some() {
        remove_held_dir(workspace, READY, ready)?;
    }
    remove_held_dir(parent, name, workspace)
}

fn publish(slot @ (parent, name): Slot<'_>, workspace: &File, ready: &File) -> io::Result<()> {
    require_vacant(slot)?;
    let store = private(child(parent, CONTROL.as_ref())?)?;
    let anchor = private(child(&store, name.as_ref())?)?;
    if !names(&anchor)?.is_empty() {
        return Err(kept());
    }
    // 正文核验和目录同步都完成后才签发证明，否则撤销不能依赖该槽。
    let entries = tree::issue(ready)?;
    let root = identity(ready)?;
    workspace.sync_all()?;
    proof::save(slot, &anchor, (root, entries))
        .map_err(|error| invalid(format!("无法保存 3DMigoto 部署归属证明，请检查数据目录是否支持用户扩展属性：{error}")))?;
    verify_publication(slot, (&anchor, workspace), ready)?;
    // 先持久化独立证明，再无覆盖发布正文。中断最多留下可调查的孤立证明。
    renameat_with(workspace, READY, parent, name, RenameFlags::NOREPLACE)
        .map_err(|error| if error == rustix::io::Errno::EXIST { kept() } else { error.into() })?;
    confirm_publication(slot, workspace, ready)
}

fn verify_publication(slot: Slot<'_>, (anchor, workspace): (&File, &File), ready: &File) -> io::Result<()> {
    // 长时间读取正文后同时复查即将改名的正文与签发证明的位置。
    if !same(ready, &directory(workspace, READY)?)? || !same(anchor, &self::anchor(slot)?)? {
        return Err(kept());
    }
    Ok(())
}

fn confirm_publication((parent, name): Slot<'_>, workspace: &File, ready: &File) -> io::Result<()> {
    // 改名后已经发生磁盘变更，复核或同步失败都必须报告部分完成。
    if !same(ready, &directory(parent, name).map_err(|_| partial())?).map_err(|_| partial())? {
        return Err(partial());
    }
    parent.sync_all().and_then(|()| workspace.sync_all()).map_err(|_| partial())
}

pub(super) fn install_dx11(data: &Path, task: &str, input: &Value) -> io::Result<()> {
    let parent = child(&open_business_path(data)?, "3DMigoto".as_ref())?;
    stage(&parent, task, |ready| {
        // Node 只构造已固定的私有暂存目录，不能直接发布或生成归属证明。
        let mut input = input.clone();
        input["stage"] = json!(format!("/proc/{}/fd/{}/.", std::process::id(), ready.as_raw_fd()));
        runtime::deploy_migoto(&input)
    })
}

struct Scratch {
    // 每次只隔离一个叶名；下次按签发时的顺序找回它而不是删除未知暂存项。
    name: String,
    path: String,
    mark: FileMark,
}

struct State {
    anchor: File,
    proof: proof::Proof,
    seal: FileMark,
    // 正式树从未取得清理权限时返回保留；隔离后再失败必须报告部分清理。
    active: bool,
    body: Option<File>,
    scratch: Option<Scratch>,
}

fn load(slot @ (parent, name): Slot<'_>, supplied: Option<&File>) -> io::Result<Option<State>> {
    let named = optional(local_child(parent, name.as_ref())).map_err(|_| kept())?;
    let anchor = optional(anchor(slot)).map_err(|_| kept())?;
    let Some(anchor) = anchor else {
        // 已看到部署但没有证明时不能走空槽路径。
        return if named.is_none() && supplied.is_none() { Ok(None) } else { Err(kept()) };
    };
    State::inspect_slot(slot, anchor, (named, supplied))
}

fn same_optional(left: Option<&File>, right: Option<&File>) -> io::Result<bool> {
    match (left, right) {
        (None, None) => Ok(true),
        (Some(left), Some(right)) => same(left, right),
        _ => Ok(false),
    }
}

impl State {
    fn inspect_slot(slot: Slot<'_>, anchor: File, (named, supplied): (Option<File>, Option<&File>)) -> io::Result<Option<Self>> {
        let names = names(&anchor).map_err(|_| kept())?;
        let unloading = names.iter().any(|item| item == BODY || item.starts_with(LEAF));
        // 隔离内容在场时，后续读错不能按完全没有开始清理处理。
        let fail = |_| if unloading { partial() } else { kept() };
        let active = named.is_some();
        // 调用者固定的部署与当前名字必须一致；正式正文和隔离正文不能同时出现。
        if !same_optional(named.as_ref(), supplied).map_err(fail)? || (active && unloading) {
            return Err(fail(conflict()));
        }
        if !active && names.is_empty() {
            return Ok(None);
        }
        Self::read_signed(slot, anchor, (named, names)).map(Some).map_err(fail)
    }

    fn read_signed(slot: Slot<'_>, anchor: File, (named, names): (Option<File>, Vec<String>)) -> io::Result<Self> {
        let (proof, seal) = proof::load(slot, &anchor)?;
        let active = named.is_some();
        let body = match named {
            Some(dir) => Some(dir),
            None => optional(directory(&anchor, BODY))?,
        };
        let scratch = read_scratch(&anchor, &proof, &names)?;
        // 叶子的清理属于隔离正文，缺少正文时不能独自认领它。
        if scratch.is_some() && body.is_none() {
            return Err(conflict());
        }
        Ok(Self { anchor, proof, seal, active, body, scratch })
    }
}

fn read_scratch(anchor: &File, proof: &proof::Proof, names: &[String]) -> io::Result<Option<Scratch>> {
    // 只认可叶号的规范拼写，并且叶号必须指向签发时的同一个节点。
    let mut scratch = None;
    for name in names.iter().filter(|name| !matches!(name.as_str(), proof::NAME | BODY)) {
        let index: usize = name.strip_prefix(LEAF).and_then(|index| index.parse().ok()).ok_or_else(conflict)?;
        if scratch.is_some() || *name != format!("{LEAF}{index}") {
            return Err(conflict());
        }
        let (path, expected) = proof.entries.iter().nth(index).ok_or_else(conflict)?;
        let file = pinned(anchor, name)?;
        let (node, mark) = observe(&file, false)?;
        // 仅允许已清空的目录进入单叶隔离，未知子项仍须保留。
        if &node != expected || (mark.directory && !self::names(&directory(anchor, name)?)?.is_empty()) {
            return Err(conflict());
        }
        scratch = Some(Scratch { name: name.clone(), path: path.clone(), mark });
    }
    Ok(scratch)
}

impl State {
    fn fail(&self) -> io::Error {
        if self.active { kept() } else { partial() }
    }

    fn checked(&self) -> io::Result<Marks> {
        // 正式部署必须完整；隔离正文允许缺少以前已经移除的同一批叶名。
        let Some(body) = &self.body else { return Ok(Marks::new()) };
        if identity(body)? != self.proof.root {
            return Err(conflict());
        }
        let marks = tree::check(body, &self.proof.entries, self.active)?;
        // 不能在正文和单叶隔离中同时看到同一被签发的相对路径。
        if self.scratch.as_ref().is_some_and(|scratch| marks.contains_key(&scratch.path)) {
            return Err(conflict());
        }
        Ok(marks)
    }

    fn ensure_slot(&self, slot @ (parent, name): Slot<'_>) -> io::Result<()> {
        self.ensure_proof(slot)?;
        let active = optional(directory(parent, name))?;
        let body = optional(directory(&self.anchor, BODY))?;
        let selected = match (self.active, active, body) {
            (true, Some(active), None) => Some(active),
            (false, None, body) => body,
            _ => return Err(conflict()),
        };
        if !same_optional(selected.as_ref(), self.body.as_ref())? {
            return Err(conflict());
        }
        Ok(())
    }

    fn ensure_proof(&self, slot: Slot<'_>) -> io::Result<()> {
        // 重新固定父目录与证明；之前通过校验不能授权同名替代品。
        if !self.anchor_matches(slot)? || FileMark::capture(&pinned(&self.anchor, proof::NAME)?)? != self.seal {
            return Err(conflict());
        }
        Ok(())
    }

    fn anchor_matches(&self, slot: Slot<'_>) -> io::Result<bool> {
        same(&self.anchor, &anchor(slot)?)
    }

    fn sync_move(&self, parent: &File) -> io::Result<()> {
        self.anchor.sync_all()?;
        parent.sync_all()
    }

    fn detach(&mut self, slot @ (parent, name): Slot<'_>) -> io::Result<Marks> {
        self.ensure_slot(slot).map_err(|_| kept())?;
        renameat_with(parent, name, &self.anchor, BODY, RenameFlags::NOREPLACE).map_err(|_| kept())?;
        // 改名之后才改变当前阶段，后续不再用正式名字确认同一正文。
        self.active = false;
        let detached = self
            .sync_move(parent)
            .and_then(|()| self.ensure_slot(slot))
            .and_then(|()| tree::check(self.body.as_ref().ok_or_else(conflict)?, &self.proof.entries, true));
        // 还未删除任何正文。原名已被占用时，隔离正文保留供下次检查。
        if detached.is_err() && self.anchor_matches(slot).unwrap_or(false) {
            self.restore_move(BODY, (parent, name));
        }
        detached.map_err(|_| partial())
    }

    fn restore_move(&self, from: &str, (parent, to): Slot<'_>) {
        // 回滚仅尽力而为；不覆盖已经出现的新对象，也不替换最初的错误。
        if renameat_with(&self.anchor, from, parent, to, RenameFlags::NOREPLACE).is_ok() {
            let _ = self.sync_move(parent);
        }
    }

    fn discard_scratch(&self, name: &str, mark: &FileMark) -> io::Result<()> {
        // 单叶在复核后仍可能被替换；解除之前核对刚打开的隔离项。
        let current = pinned(&self.anchor, name)?;
        if FileMark::capture(&current)? != *mark {
            return Err(conflict());
        }
        let flags = if mark.directory { AtFlags::REMOVEDIR } else { AtFlags::empty() };
        unlinkat(&self.anchor, name, flags)?;
        self.anchor.sync_all()
    }

    fn take_leaf(&self, slot: Slot<'_>, (index, path, expected): (usize, &str, &FileMark)) -> io::Result<()> {
        self.ensure_slot(slot)?;
        let (parent, leaf) = self.leaf_parent(path)?;
        // 改名与事后复查期间仍固定原叶，防止它的 inode 过早回收。
        let held = pinned(&parent, leaf)?;
        let before = checked_leaf(&held, expected)?;
        let isolated = format!("{LEAF}{index}");
        renameat_with(&parent, leaf, &self.anchor, isolated.as_str(), RenameFlags::NOREPLACE)?;
        let moved = pinned(&self.anchor, &isolated).and_then(|file| FileMark::capture(&file)).ok().filter(|mark| before.after_rename(mark));
        let Some(mark) = moved else {
            // 不删改名时换入的对象；还原也绝不覆盖。
            self.restore_move(&isolated, (&parent, leaf));
            return Err(conflict());
        };
        self.sync_move(&parent)?;
        self.ensure_slot(slot)?;
        self.discard_scratch(&isolated, &mark)
    }

    fn leaf_parent<'a>(&self, path: &'a str) -> io::Result<(File, &'a str)> {
        let body = self.body.as_ref().ok_or_else(conflict)?;
        let (owner, leaf) = path.rsplit_once('/').unwrap_or((".", path));
        let parent = directory(body, owner)?;
        // 子项清理也受父目录代次约束，单独核对叶名不足以证明父目录原样。
        let parent_id = if owner == "." { &self.proof.root } else { &self.proof.entries.get(owner).ok_or_else(conflict)?.id };
        if &identity(&parent)? != parent_id {
            return Err(conflict());
        }
        Ok((parent, leaf))
    }

    fn finish(mut self, slot @ (parent, _): Slot<'_>, marks: Marks) -> io::Result<()> {
        self.ensure_slot(slot)?;
        if let Some(scratch) = &self.scratch {
            self.discard_scratch(&scratch.name, &scratch.mark)?;
        }
        // 逆序保证子项先于父目录；只对清单核对过且仍在位的叶名做隔离。
        for (index, path) in self.proof.entries.keys().enumerate().rev() {
            if let Some(mark) = marks.get(path) {
                self.take_leaf(slot, (index, path, mark))?;
            }
        }
        // 必须移除已固定且空的正文，随后再确认私有槽只剩原始证明。
        if let Some(body) = &self.body {
            self.ensure_slot(slot)?;
            remove_held_dir(&self.anchor, BODY, body)?;
            self.body = None;
        }
        self.sync_move(parent)?;
        self.ensure_slot(slot)?;
        // 证明最后删除，确保断点始终保留原正文与叶号的授权关系。
        if names(&self.anchor)? != [proof::NAME] {
            return Err(conflict());
        }
        unlinkat(&self.anchor, proof::NAME, AtFlags::empty())?;
        self.anchor.sync_all()
    }
}

fn checked_leaf(held: &File, expected: &FileMark) -> io::Result<FileMark> {
    let before = FileMark::capture(held)?;
    // 清理子项会改变父目录时间；空目录仍须核对原身份。
    let matched = if expected.directory {
        before.identity == expected.identity && names(&File::open(descriptor(held))?)?.is_empty()
    } else {
        &before == expected
    };
    if !matched {
        return Err(conflict());
    }
    Ok(before)
}

pub(super) fn verify(parent: &File, name: &str, directory: Option<&File>) -> io::Result<bool> {
    let slot = (parent, name);
    let Some(state) = load(slot, directory)? else { return Ok(false) };
    // 清理计划只读取并核对证明，不提前改变任何模式的目录。
    state.checked().and_then(|_| state.ensure_slot(slot)).map_err(|_| state.fail())?;
    Ok(true)
}

pub(super) fn retire(parent: &File, name: &str, directory: Option<&File>) -> io::Result<()> {
    let slot = (parent, name);
    let Some(mut state) = load(slot, directory)? else { return Ok(()) };
    let mut marks = state.checked().map_err(|_| state.fail())?;
    if state.active {
        marks = state.detach(slot)?;
    }
    state.finish(slot, marks).map_err(|_| partial())
}

#[cfg(test)]
mod tests;
