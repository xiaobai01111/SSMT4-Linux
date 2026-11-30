//! 未知项只在活动缓存和有现存业务见证的父目录中计量。目录名本身不授权遍历。

use super::{Inventory, Observation, Reason, Stamp, Unclaimed};
use crate::server::{
    filesystem::{descriptor, open_existing},
    task_cache,
};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

const RESOURCE: &str = "resource";
const SEQUENCE: &str = "sequence.json";
// 最后一级链接可以固定自身。中间链接和同设备 bind mount 都不能当作受管目录。
const LOCAL: ResolveFlags = ResolveFlags::NO_XDEV.union(ResolveFlags::NO_SYMLINKS).union(ResolveFlags::BENEATH);

#[derive(Clone, Copy)]
struct Witness<'a> {
    path: &'a Path,
    stamp: &'a Stamp,
}

#[derive(Default)]
struct Scope<'a> {
    // 同一路径有时由两个来源观测。只有当前物理对象与某一已观测身份相符才去重。
    names: BTreeMap<&'a Path, Vec<&'a Stamp>>,
    // 目录可能有多个见证。暂停、结算和故障回读间删掉单件不等于整个范围失效。
    parents: BTreeMap<&'a Path, Vec<Witness<'a>>>,
}

impl<'a> Scope<'a> {
    fn observed(root: &Path, entries: &'a [Observation], tasks: &'a [(PathBuf, Stamp)]) -> Self {
        let mut scope = Self::default();
        // 成功任务的最后一份介质可能已清空。SQLite 绑定的目录仍是一级盘点见证。
        for (name, stamp) in tasks {
            if let Some(path) = local_path(root, name) {
                scope.parents.entry(path).or_default().push(Witness { path, stamp });
            }
        }
        for member in entries {
            let Some(path) = local_path(root, &member.path) else {
                continue;
            };
            scope.include(Witness { path, stamp: &member.stamp });
        }
        scope
    }

    fn include(&mut self, witness: Witness<'a>) {
        self.names.entry(witness.path).or_default().push(witness.stamp);
        // 已观测目录可以只是占位标记。仅其祖先得到见证，正文要有独立认领。
        // 根目录单独扫描，不为每个来源重复增加一个见证。
        for parent in witness.path.ancestors().skip(1).take_while(|p| !p.as_os_str().is_empty()) {
            self.parents.entry(parent).or_default().push(witness);
        }
    }

    fn claims(&self, path: &Path, stamp: &Stamp) -> bool {
        let known = self.names.get(path);
        known.is_some_and(|known| known.iter().any(|entry| same(entry, stamp)))
    }
}

fn local_path<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    // 卷外暂存可由自身来源认领，未知项盘点不能因此枚举其目标父目录。
    let relative = path.strip_prefix(root).ok()?;
    let valid = !relative.as_os_str().is_empty() && relative.components().all(|part| matches!(part, Component::Normal(_)));
    valid.then_some(relative)
}

fn same(a: &Stamp, b: &Stamp) -> bool {
    // 挂载身份也是对象身份的一部分。这里仅决定计量范围，更强的操作复核另持业务锁。
    (a.device, a.inode, a.mount) == (b.device, b.inode, b.mount)
}

pub(super) fn collect(root: &Path, out: &mut Inventory) -> io::Result<()> {
    // 上层已固定数据布局；退出前还会核对活动根，避免发布换盘过程中的扫描。
    let data = root.parent().ok_or_else(|| io::Error::other("缓存根没有数据目录"))?;
    let name = root.file_name().ok_or_else(|| io::Error::other("缓存根缺少目录名"))?;
    let cache = task_cache::local_child(&open_existing(data)?, name)?;
    // 只借阅先完成的来源记录，本轮发现的未知项不能反过来扩展扫描范围。
    let scope = Scope::observed(root, &out.entries, &out.task_directories);
    let mut scan = Scan { root, scope: &scope, issues: &mut out.issues, items: Vec::new(), managed: HashMap::new() };
    scan.directory(Path::new(""), &cache);
    scan.resource(&cache);
    // 受管目录按记录单独核对。某个受托范围离线仍保留其他目录的结果。
    for (path, witnesses) in scope.parents.iter().filter(|(path, _)| **path != Path::new(RESOURCE)) {
        let registered = registered_directory(&cache, path, witnesses);
        scan.list(path, registered);
    }
    out.unclaimed.extend(scan.finish());
    Ok(())
}

struct Scan<'a> {
    root: &'a Path,
    scope: &'a Scope<'a>,
    issues: &'a mut Vec<String>,
    items: Vec<Unclaimed>,
    // 暂存已检查的范围身份，回读父目录时出现的入口按同一对象去重。
    managed: HashMap<PathBuf, Stamp>,
}

impl Scan<'_> {
    fn resource(&mut self, cache: &File) {
        // 资源恢复区是固定登记目录。未启动资源功能时不存在，也不构成离线错误。
        let path = Path::new(RESOURCE);
        let opened = task_cache::local_child(cache, path.as_os_str());
        // 以前已有盘点见证的资源目录消失时，按离线范围报告而非当作未启用。
        if opened.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::NotFound) && !self.scope.parents.contains_key(path) {
            return;
        }
        self.list(path, opened);
    }

    fn list(&mut self, path: &Path, opened: io::Result<File>) {
        match opened {
            Ok(held) => self.directory(path, &held),
            Err(error) => self.issue(path, error),
        }
    }

    fn directory(&mut self, path: &Path, held: &File) {
        let scanned = self.read_directory(path, held);
        if let Err(error) = scanned {
            self.issue(path, error);
        }
    }

    fn read_directory(&mut self, relative: &Path, held: &File) -> io::Result<()> {
        // 通过固定目录句柄枚举一级，目录项改名后的重新打开也仍受同一锚点约束。
        self.managed.insert(self.root.join(relative), Stamp::capture(held)?);
        for member in fs::read_dir(descriptor(held))? {
            let checked = member.and_then(|entry| self.entry(relative, held, &entry.file_name()));
            // 单个目录项不可读不会截断其余同级项。
            match checked {
                Ok(Some(item)) => self.items.push(item),
                Ok(None) => (),
                Err(error) => self.issue(relative, error),
            }
        }
        Ok(())
    }

    fn entry(&self, relative: &Path, held: &File, name: &std::ffi::OsStr) -> io::Result<Option<Unclaimed>> {
        let path = relative.join(name);
        // 根级分配器高水位属于持久业务控制数据，不能当缓存残留。
        if path == Path::new(SEQUENCE) {
            return Ok(None);
        }
        let observed = pin(held, Path::new(name)).and_then(|file| measure(&file));
        let (stamp, reason) = observed.map_err(|error| io::Error::other(format!("{}：{error}", path.display())))?;
        // 同名替换物依然是未知项，不能继承旧来源的归属。
        if self.scope.claims(&path, &stamp) {
            return Ok(None);
        }
        Ok(Some(Unclaimed { path: self.root.join(path), stamp, reason }))
    }

    fn issue(&mut self, path: &Path, error: io::Error) {
        // 保留受影响的范围和原错误，未知或脱机目录不能以零字节混入汇总。
        self.issues.push(format!("未知缓存范围 {}：{error}", self.root.join(path).display()));
    }

    fn finish(self) -> impl Iterator<Item = Unclaimed> {
        // 若入口已经作为受管目录处理，只计正文，不把空的基础目录重复算成垃圾。
        let managed = self.managed;
        self.items.into_iter().filter(move |item| {
            let known = managed.get(&item.path);
            !known.is_some_and(|known| same(known, &item.stamp))
        })
    }
}

fn registered_directory(root: &File, path: &Path, witnesses: &[Witness<'_>]) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let held = File::from(openat2(root, path, flags, Mode::empty(), LOCAL)?);
    // 仅在从当前父目录仍能打开相同物理见证时枚举一级，防止路径换名后遍历替换目录。
    let verified = witnesses.iter().any(|witness| witness_matches(&held, path, *witness).unwrap_or(false));
    if verified {
        return Ok(held);
    }
    Err(io::Error::other("登记的文件身份无法复核，未遍历目录"))
}

fn witness_matches(parent: &File, relative: &Path, witness: Witness<'_>) -> io::Result<bool> {
    // 借用已固定父目录核对，即使展示路径被换成另一棵树，也不会枚举替代物。
    let path = witness.path.strip_prefix(relative).map_err(io::Error::other)?;
    if path.as_os_str().is_empty() {
        // 父目录本身已有独立身份，不要求为占用统计保留一个哨兵文件。
        return Ok(same(&Stamp::capture(parent)?, witness.stamp));
    }
    let file = pin(parent, path)?;
    Ok(same(&Stamp::capture(&file)?, witness.stamp))
}

fn pin(parent: &File, path: &Path) -> io::Result<File> {
    // O_PATH 固定链接本身及特殊文件的元数据，不跟随目标或进入挂载点。
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat2(parent, path, flags, Mode::empty(), LOCAL)?.into())
}

fn measure(file: &File) -> io::Result<(Stamp, Reason)> {
    // 未知项也是已实际测得分配块的条目；普通文件、链接和目录入口保留各自原因。
    let stamp = Stamp::capture(file)?;
    let reason = match file.metadata()?.file_type() {
        kind if kind.is_dir() => Reason::known("cache.reason.unownedDirectory", "目录缺少受管凭据，只计量入口，正文未遍历"),
        kind if kind.is_symlink() => Reason::known("cache.reason.unownedLink", "链接缺少受管凭据，只计量链接自身"),
        _ => Reason::known("cache.reason.unownedEntry", "没有业务凭据可确认此缓存条目的归属"),
    };
    Ok((stamp, reason))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::cache_management::{Claim, Owner, Source, Usage};
    use std::{collections::BTreeSet, os::unix::fs::symlink};

    fn fixture(root: &Path, name: &str) -> io::Result<PathBuf> {
        // 文件和目录都以生产边界为准；测试只写准备的临时树。
        let path = root.join(name);
        fs::create_dir_all(path.parent().expect("测试文件有父目录"))?;
        let result = fs::write(&path, b"fixture bytes");
        result?;
        Ok(path)
    }

    fn observed(out: &mut Inventory, path: PathBuf) -> io::Result<()> {
        // 业务盘点先固定文件。后续同名替换必须用手头记录才看得出差异。
        let file = File::open(&path)?;
        let claim = Claim {
            owner: Owner { source: Source::Download, task: Some(1), label: "测试".into() },
            key: "fixture".into(),
            usage: Usage::InUse,
            reason: "已登记文件".into(),
        };
        out.observe(claim, path, &file)
    }

    #[test]
    fn visits_proven_parents_and_lists_unregistered_directories_once() -> io::Result<()> {
        let data = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let cache = data.path().join("cache");
        let mut out = Inventory::default();
        // 深处的已登记文件可以证明连续的缓存祖先，但不会授权卷外文件的邻居。
        observed(&mut out, fixture(&cache, "1/transfers/part/log.json")?)?;
        observed(&mut out, fixture(outside.path(), "registered-stage")?)?;
        fixture(outside.path(), "nearby-user-file")?;
        fixture(&cache, "sequence.json")?;
        // 在可查一级放一个未知文件和两个未知分支，分支下面也放文件验证遍历停止。
        fixture(&cache, "1/transfers/part/unknown-body")?;
        fixture(&cache, "1/unknown-level/hidden")?;
        fixture(&cache, "orphan/nested/user-body")?;
        fs::create_dir(cache.join(RESOURCE))?;
        symlink(outside.path(), cache.join("1/transfers/part/link"))?;

        collect(&cache, &mut out)?;
        let reported: BTreeSet<_> = out.unclaimed.iter().map(|item| item.path.strip_prefix(&cache).unwrap()).collect();
        // 两种未知目录只出现入口。固定空资源目录、分配器高水位和卷外文件不参与。
        let expected = ["1/transfers/part/unknown-body", "1/transfers/part/link", "1/unknown-level", "orphan"];
        assert_eq!(reported, expected.into_iter().map(Path::new).collect());
        assert!(out.issues.is_empty());
        // 即使链接目标是目录，仍只计量链接自身的身份和分配块。
        assert!(
            out.unclaimed
                .iter()
                .any(|item| item.path.ends_with("link") && !item.stamp.directory && item.reason.code == Some("cache.reason.unownedLink"))
        );
        assert!(out.unclaimed.iter().any(|item| item.path.ends_with("orphan")
            && item.stamp.directory
            && item.reason.code == Some("cache.reason.unownedDirectory")));
        Ok(())
    }

    #[test]
    fn stale_scope_keeps_replacement_and_counts_other_known_areas() -> io::Result<()> {
        let data = tempfile::tempdir()?;
        let cache = data.path().join("cache");
        let mut out = Inventory::default();
        observed(&mut out, fixture(&cache, "1/transfer/receipt")?)?;
        let moved = fs::rename(cache.join("1"), data.path().join("detached"));
        moved?;
        // 等字节同名见证来自替换目录，不能证明换入的目录属于任务。
        fixture(&cache, "1/transfer/receipt")?;
        fixture(&cache, "1/transfer/keep")?;
        let surviving = fixture(&cache, "resource/unclaimed.toml")?;
        collect(&cache, &mut out)?;
        assert!(out.issues.iter().any(|issue| issue.contains("登记的文件身份无法复核")));
        // 坏任务只留下入口和问题，固定资源区继续交付可用的小计。
        let reported: BTreeSet<_> = out.unclaimed.iter().map(|item| item.path.as_path()).collect();
        assert_eq!(reported, [cache.join("1").as_path(), surviving.as_path()].into());
        Ok(())
    }

    #[test]
    fn rejects_cross_mount_entries() -> io::Result<()> {
        let parent = open_existing(Path::new("/"))?;
        let proc = open_existing(Path::new("/proc"))?;
        // 用正在运行的 Linux procfs 验证内核边界，不挂载或改动临时树。
        assert_ne!(Stamp::capture(&parent)?.mount, Stamp::capture(&proc)?.mount);
        let error = pin(&parent, Path::new("proc")).expect_err("盘点应拒绝挂载别名");
        assert_eq!(error.raw_os_error(), Some(rustix::io::Errno::XDEV.raw_os_error()));
        Ok(())
    }
}
