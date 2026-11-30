//! 重组器只重写冻结清单中未提交的叶文件；已验文件与所有陌生对象都不能被覆盖。
use super::{ChunkFile, WrittenFiles, invalid};
use crate::server::{filesystem::descriptor, game_install::deploy::regular, task_cache};
use rustix::fs::{AtFlags, unlinkat};
use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub(super) fn reconcile(root: &File, files: &[ChunkFile], saved: &WrittenFiles<'_>) -> io::Result<()> {
    let names: HashSet<_> = files.iter().map(|f| Path::new(&f.path)).collect();
    // 允许访问的祖先列表只来自冻结清单，目录扫描无法扩张它。
    let dirs: HashSet<_> = names.iter().flat_map(|path| path.ancestors().skip(1)).collect();
    let mut pending = vec![PathBuf::new()];
    while let Some(path) = pending.pop() {
        // 路径只描述清单相对位置；实际枚举仍借助核验后的父级句柄。
        let parent = open_parent(root, &path)?;
        for item in fs::read_dir(descriptor(&parent))? {
            let item = item?;
            let child = path.join(item.file_name());
            visit((&item, child), (&parent, &mut pending), (&dirs, &names, saved))?;
        }
    }
    Ok(())
}

fn visit(
    (item, child): (&fs::DirEntry, PathBuf),
    (parent, pending): (&File, &mut Vec<PathBuf>),
    (dirs, names, saved): (&HashSet<&Path>, &HashSet<&Path>, &WrittenFiles<'_>),
) -> io::Result<()> {
    if is_directory(item, &child, dirs)? {
        pending.push(child);
        return Ok(());
    }
    reconcile_file((parent, &child), (names, saved))
}

// 只有被冻结清单引用为祖先的目录可被遍历。
fn is_directory(item: &fs::DirEntry, path: &Path, dirs: &HashSet<&Path>) -> io::Result<bool> {
    Ok(item.file_type()?.is_dir() && dirs.contains(path))
}

// 使用逐级固定的同卷目录句柄，拒绝把后续目录遍历重定向到链接目标。
fn open_parent(root: &File, path: &Path) -> io::Result<File> {
    path.iter().try_fold(root.try_clone()?, |parent, name| task_cache::local_child(&parent, name))
}

// 只有清单内的未完成成员可由重放者重新创建。
fn reconcile_file((dir, path): (&File, &Path), (names, saved): (&HashSet<&Path>, &WrittenFiles<'_>)) -> io::Result<()> {
    if !names.contains(path) {
        return Err(invalid(format!("候选目录含清单外对象：{}", path.display())));
    }
    let name = path.to_str().ok_or_else(|| invalid("候选文件名不合法"))?;
    // 已提交对象的身份由检查点加载器再次核对，清理器不改写它们。
    if saved.contains_key(name) {
        return Ok(());
    }
    discard(dir, path.file_name().ok_or_else(|| invalid("缺少文件名"))?)
}

fn discard(dir: &File, name: &std::ffi::OsStr) -> io::Result<()> {
    let _partial = regular(dir, name.as_ref())?;
    // 这里只清除部署日志认领的私有候选内、计划已知的未提交叶文件。
    unlinkat(dir, name, AtFlags::empty())?;
    Ok(())
}
