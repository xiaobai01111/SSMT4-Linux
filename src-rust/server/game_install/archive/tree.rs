//! 解包目标不是 merge 目录。只允许重访本次创建的目录，绝不以路径存在作为覆盖授权。

use super::{LIMIT, invalid};
use crate::server::{
    game_install::manifest::{component_key, validate_path},
    task_cache,
};
use rustix::fs::{Mode, OFlags, ResolveFlags, mkdirat, openat2};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    fs::{self, File},
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
};

struct Node {
    spelling: Box<str>,
    index: usize,
    // 文件不允许二次访问；目录另存 inode，防止私有目标树意外换绑。
    directory: Option<(u64, u64)>,
    explicit: bool,
}

pub(super) struct Tree<'a> {
    root: &'a File,
    wrapper: &'a str,
    resume: bool,
    checkpointed: bool,
    // 包装祖先只用于鉴别显式目录项，不会作为游戏内容写入目标。
    wrappers: HashSet<Box<str>>,
    nodes: HashMap<(usize, String), Node>,
}

// inode 只在所在设备内唯一，比较时不能丢失 dev。
fn identity(dir: &File) -> io::Result<(u64, u64)> {
    let meta = dir.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

impl<'a> Tree<'a> {
    pub fn new(root: &'a File, wrapper: &'a str) -> io::Result<Self> {
        // 通过描述符枚举，避免再次解析调用者可能已被替换的目录路径。
        let mut entries = fs::read_dir(format!("/proc/self/fd/{}", root.as_raw_fd()))?;
        if entries.next().transpose()?.is_some() {
            return Err(invalid("解包目标不是新建空目录"));
        }
        Self::checked_root(root, wrapper, (false, false))
    }

    pub(super) fn for_blocks(root: &'a File, resume: bool) -> io::Result<Self> {
        // 新任务先拒绝非空候选；恢复者由冻结清单和文件检查点完成逐项对账。
        if !resume {
            return Self::new(root, ".").map(|tree| Self { checkpointed: true, ..tree });
        }
        Self::checked_root(root, ".", (true, true))
    }

    fn checked_root(root: &'a File, wrapper: &'a str, (resume, checkpointed): (bool, bool)) -> io::Result<Self> {
        if wrapper != "." {
            validate_path(wrapper)?;
        }
        let meta = root.metadata()?;
        // 工作用户之外不能有写入权限，否则目录身份验证不足以证明内容的所有权。
        if !meta.is_dir() || meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
            return Err(invalid("解包目标不是私有目录"));
        }
        // 恢复路径在进入这里之前已逐项对账，不能再次按空目录规则拒绝。
        Ok(Self { root, wrapper, resume, checkpointed, wrappers: HashSet::new(), nodes: HashMap::new() })
    }

    fn wrapper_directory(&self, path: &str) -> bool {
        self.wrapper == path || self.wrapper.strip_prefix(path).is_some_and(|p| p.starts_with('/'))
    }

    fn relative<'p>(&mut self, path: &'p str, dir: bool) -> io::Result<Option<&'p str>> {
        // 只去除目录类型的一个结束斜线；不能用 Path::components 折叠 '.'、'//' 等危险拼写。
        let path = if dir { path.strip_suffix('/').unwrap_or(path) } else { path };
        validate_path(path)?;
        if self.wrapper == "." {
            return Ok(Some(path));
        }
        if let Some(relative) = path.strip_prefix(self.wrapper).and_then(|p| p.strip_prefix('/')) {
            return Ok(Some(relative));
        }
        // 多级包装根可以先声明其祖先目录；不能把旁支文件静默抛弃。
        if dir && self.wrapper_directory(path) && self.wrappers.insert(path.into()) {
            return Ok(None);
        }
        Err(invalid("包装根不符，包含旁支或重复目录"))
    }

    // 隐式祖先允许之后出现一次明确目录头；两个相同的明确目录头仍是重复成员。
    fn open_dir(&mut self, parent: &File, slot: (usize, &str), explicit: bool) -> io::Result<(usize, File)> {
        let (parent_index, name) = slot;
        let next = self.nodes.len() + 1;
        // 同级目录使用折叠后的键防止大小写和 Unicode 别名，跨父目录可同名。
        let key = (parent_index, component_key(name));
        match self.nodes.entry(key) {
            Entry::Vacant(slot) => {
                // 隐式祖先也占用节点预算，以免少量深路径绕过条目限制。
                if next > LIMIT {
                    return Err(invalid("解包目录树超限"));
                }
                create_dir(parent, name, (self.resume, self.checkpointed))?;
                let dir = task_cache::local_child(parent, name.as_ref())?;
                // 保存原始拼写用于后续打开，并记住创建时的目录身份。
                slot.insert(Node { spelling: name.into(), index: next, explicit, directory: Some(identity(&dir)?) });
                Ok((next, dir))
            }
            Entry::Occupied(mut slot) => slot.get_mut().reopen(parent, name, explicit),
        }
    }

    fn create_file(&mut self, parent: &File, index: usize, name: &str) -> io::Result<File> {
        let next = self.nodes.len() + 1;
        if next > LIMIT {
            return Err(invalid("解包目录树超限"));
        }
        let Entry::Vacant(slot) = self.nodes.entry((index, component_key(name))) else {
            return Err(invalid("文件路径重复或冲突"));
        };
        // 独占创建与 NO_XDEV/NO_SYMLINKS 同时生效，输入元数据不能改变权限或销毁已有条目。
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let policy = ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH;
        let file = File::from(openat2(parent, name, flags, Mode::RUSR | Mode::WUSR, policy)?);
        // 只有独占创建成功的叶节点可以出现在本次归档的目录映射中。
        slot.insert(Node { spelling: name.into(), index: next, explicit: true, directory: None });
        Ok(file)
    }

    pub fn destination(&mut self, path: &str, dir: bool) -> io::Result<Option<File>> {
        let Some(relative) = self.relative(path, dir)? else {
            return Ok(None);
        };
        let mut parts = relative.split('/').peekable();
        let mut parent = None;
        let mut index = 0;
        // 每一级相对于上次已打开的父目录处理，不重新从字符串解析整条路径。
        while let Some(name) = parts.next() {
            let fd = parent.as_ref().unwrap_or(self.root);
            let leaf = parts.peek().is_none();
            // 只有文件叶节点返回写入句柄；显式目录与包装目录不接收正文。
            if leaf && !dir {
                return self.create_file(fd, index, name).map(Some);
            }
            let child;
            (index, child) = self.open_dir(fd, (index, name), leaf)?;
            parent = Some(child);
        }
        Ok(None)
    }
}

// 逐文件断点需要目录名先落盘；归档继续在整树封印时同步。
fn create_dir(parent: &File, name: &str, (resume, checkpointed): (bool, bool)) -> io::Result<()> {
    match mkdirat(parent, name, Mode::RWXU) {
        Ok(()) if checkpointed => parent.sync_all(),
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::EXIST) if resume => parent.sync_all(),
        Err(e) => Err(e.into()),
    }
}

impl Node {
    fn reopen(&mut self, parent: &File, name: &str, explicit: bool) -> io::Result<(usize, File)> {
        if self.spelling.as_ref() != name || self.explicit && explicit || self.directory.is_none() {
            return Err(invalid("目录名与已有条目冲突"));
        }
        // 与初次创建时的 inode 比较，而不是用后续 open 成功来证明所有权。
        let dir = task_cache::local_child(parent, name.as_ref())?;
        if Some(identity(&dir)?) != self.directory {
            return Err(invalid("解包目录已被替换"));
        }
        self.explicit |= explicit;
        Ok((self.index, dir))
    }
}
