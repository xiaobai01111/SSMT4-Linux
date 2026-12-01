//! 外部根仅授权相对目标；每一层都拒绝同盘挂载别名、链接和非私有写权限。

use super::{invalid, slots};
use crate::server::{game_install::manifest, task_cache};
use serde::{Deserialize, Serialize};
use std::{fs::File, io, os::unix::fs::MetadataExt, time::UNIX_EPOCH};

mod evidence;
mod target;
pub(super) use evidence::{Preimage, Stamp};
pub(super) use target::{Table, Target};

// 目录内容变化不改变代次；既有祖先始终通过设备、inode 和出生时间重新确认。
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Anchor {
    depth: usize,
    node: (u64, u64),
    born: (u64, u32),
}

// 对外只持有安全父目录，不通过布局中的映射链接打开正文。
pub(super) struct Location<'a> {
    pub dir: File,
    pub name: &'a str,
    depth: usize,
    parents: &'a str,
}

// 子目录复用任务目录策略，根不经过该检查，需单独核对写权限。
pub(super) fn check_root(root: &File) -> io::Result<()> {
    let meta = root.metadata()?;
    if !meta.is_dir() || meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        return Err(invalid("外部目录所有者或写权限异常"));
    }
    Ok(())
}

impl<'a> Location<'a> {
    pub fn locate(root: &File, path: &'a str) -> io::Result<Self> {
        Self::walk(root, path, None)
    }

    pub fn materialize(root: &File, path: &'a str, anchor: &Anchor) -> io::Result<Self> {
        Self::walk(root, path, Some(anchor))
    }

    fn walk(root: &File, path: &'a str, anchor: Option<&Anchor>) -> io::Result<Self> {
        validate_relative(path)?;
        check_root(root)?;
        let (parents, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut place = Self { dir: root.try_clone()?, name, depth: 0, parents };
        place.check_anchor(anchor)?;
        for part in components(parents) {
            let Some(dir) = place.child(part, anchor)? else { break };
            place.dir = dir;
            place.depth += 1;
            place.check_anchor(anchor)?;
        }
        place.require_depth(anchor)?;
        Ok(place)
    }

    fn require_depth(&self, expected: Option<&Anchor>) -> io::Result<()> {
        // 找不到原有祖先时不尝试补建同名树，也不能把丢失降为普通新增。
        if expected.is_some_and(|expected| expected.depth > self.depth) {
            return Err(invalid("预览时存在的外部目录已丢失"));
        }
        Ok(())
    }

    fn child(&self, name: &str, anchor: Option<&Anchor>) -> io::Result<Option<File>> {
        let create = anchor.is_some_and(|expected| expected.depth <= self.depth);
        // 不复建换走的原有祖先；只在核对过的树下创建丢失的分量。
        match task_cache::local_child(&self.dir, name.as_ref()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.missing_child(name, create),
            result => result.map(Some),
        }
    }

    fn missing_child(&self, name: &str, create: bool) -> io::Result<Option<File>> {
        if create {
            return task_cache::child(&self.dir, name.as_ref()).map(Some);
        }
        Ok(None)
    }

    // 不保存目录 mtime；其他成员的更新会自然改变共享父目录的时间。
    pub fn anchor(&self) -> io::Result<Anchor> {
        let meta = self.dir.metadata()?;
        let born = meta.created()?.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        Ok(Anchor { depth: self.depth, node: (meta.dev(), meta.ino()), born: (born.as_secs(), born.subsec_nanos()) })
    }

    // 只匹配持久证据记下的那一级，新建下级目录不能替代这个祖先。
    fn check_anchor(&self, expected: Option<&Anchor>) -> io::Result<()> {
        if let Some(expected) = expected
            && expected.depth == self.depth
            && self.anchor()? != *expected
        {
            return Err(invalid("预览后外部目录已换绑"));
        }
        Ok(())
    }

    // 缺失父目录时定位结果仍保留最深的已验证祖先，但不能打开叶子。
    fn complete(&self) -> bool {
        self.depth == components(self.parents).count()
    }

    // 已固定的父目录仍可能被移走，读验收和发布前都从源根重新确认名称。
    pub fn check_current(&self, root: &File, path: &str) -> io::Result<()> {
        let current = Location::locate(root, path)?;
        if !current.complete() || current.anchor()? != self.anchor()? {
            return Err(invalid("外部文件的父目录已移动或换绑"));
        }
        Ok(())
    }

    pub fn require_file(&self, expected: Option<Stamp>) -> io::Result<()> {
        // 读旧句柄成功不代表它仍占用原名，发布和摘要验收都要核对同一个叶子。
        if self.file()?.map(|(_, stamp)| stamp) != expected {
            return Err(invalid("外部文件在核对期间已改变"));
        }
        Ok(())
    }

    pub fn file(&self) -> io::Result<Option<(File, Stamp)>> {
        if !self.complete() {
            return Ok(None);
        }
        regular(&self.dir, self.name)
    }
}

fn validate_relative(path: &str) -> io::Result<()> {
    manifest::validate_path(path)?;
    // 正文不能指向私有槽，即使清单直接声明了合法的相对组件。
    let reserved = path.split('/').any(|part| part.get(..slots::PREFIX.len()).is_some_and(|p| p.eq_ignore_ascii_case(slots::PREFIX)));
    if reserved {
        return Err(invalid("目标使用外部更新的保留目录名"));
    }
    Ok(())
}

fn components(parents: &str) -> impl Iterator<Item = &str> {
    parents.split('/').filter(|part| !part.is_empty())
}

// 成员与暂存叶子用同一类型和权限规则，不能用软链接伪造可重放的对象。
pub(super) fn regular(parent: &File, name: &str) -> io::Result<Option<(File, Stamp)>> {
    // 缺失必须来自内核查找；出现链接、挂载或特殊文件时不返回空槽。
    task_cache::open_record(parent, name.as_ref())?.map(|file| Stamp::capture(&file).map(|stamp| (file, stamp))).transpose()
}
