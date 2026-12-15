//! 布局规则独立于复制、签发和恢复，读取旧索引也要拒绝同样的保留目录。

use super::{INDEX, LEGACY_INDEX, METADATA, Paths};
use crate::{UiIssue, server::filesystem::LAUNCHER_INSTALLERS};
use std::{
    io,
    path::{Component, Path},
};

/// 只有实际绝对路径改变的类别才参与复制。
pub(super) fn moves<'a>(old: &'a Paths, new: &'a Paths) -> impl Iterator<Item = (&'a Path, &'a Path)> {
    [(&old.data, &new.data), (&old.config, &new.config)].into_iter().filter(|(a, b)| a != b).map(|(a, b)| (a.as_path(), b.as_path()))
}

/// 合并位于同一新主目录下的目标，一次重命名即可发布它的多个子目录。
pub(super) fn targets<'a>(old: &'a Paths, new: &'a Paths) -> impl Iterator<Item = &'a Path> {
    let bundled = old.data != new.data && new.config.starts_with(&new.data);
    moves(old, new).filter_map(move |(_, to)| (!bundled || to != new.config.as_path()).then_some(to))
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

// 旧索引可能带外部编辑的路径；先拒绝相对路径和所有父级跳转。
fn absolute_without_parent(path: &Path) -> bool {
    path.is_absolute() && path.components().all(|part| part != Component::ParentDir)
}

fn overlaps_control_directories(home: &Path, layout: &Paths) -> bool {
    let legacy = home.join(LEGACY_INDEX);
    // 默认主目录可以容纳固定目录；配置目录没有这一例外。
    let overlaps_fixed = |fixed: &Path| {
        (Some(layout.data.as_path()) != layout.logs.parent() && overlap(&layout.data, fixed)) || overlap(&layout.config, fixed)
    };
    overlaps_fixed(&layout.logs.with_file_name(INDEX))
        || overlaps_fixed(&layout.logs.with_file_name(METADATA))
        || overlap(&layout.data, &legacy)
        || overlap(&layout.config, &legacy)
}

fn separate(new: &Paths) -> bool {
    let reserved = [new.data.join("electron"), new.data.join("cache"), new.data.join("Game"), new.data.join(LAUNCHER_INSTALLERS)];
    // 配置不能落进日志目录、下载缓存、启动器安装包目录或游戏的 Prefix。
    let folders = [&new.config, &new.logs];
    !overlap(&new.config, &new.logs) && folders.iter().all(|p| !new.data.starts_with(p) && reserved.iter().all(|root| !overlap(p, root)))
}

pub(super) fn validate_layout(home: &Path, new: &Paths) -> io::Result<()> {
    if !absolute_without_parent(&new.data) || !absolute_without_parent(&new.config) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "存储位置不是规范的绝对路径"));
    }
    if overlaps_control_directories(home, new) {
        return Err(io::Error::other(UiIssue::new("STORAGE_RESERVED_DIRECTORIES", "数据或配置目录不得覆盖固定元数据或布局索引")));
    }
    if !separate(new) {
        return Err(io::Error::other(UiIssue::new(
            "STORAGE_RESERVED_DIRECTORIES",
            "配置、日志、任务缓存、受管游戏和窗口数据必须使用不同目录",
        )));
    }
    Ok(())
}

pub(super) fn validate(home: &Path, old: &Paths, new: &Paths) -> io::Result<()> {
    validate_layout(home, new)?;
    let browser = crate::server::metadata::browser_profile_root()?;
    // 未变动的主目录可以容纳新的子目录。其余目标不能吞并原件或位于待复制的源树内。
    let conflict = |to: &Path| {
        overlap(to, &old.config)
            || (overlap(to, &old.logs) && Some(to) != old.logs.parent())
            || old.data.starts_with(to)
            || (old.data != new.data && to.starts_with(&old.data))
            || overlap(to, &browser)
    };
    if targets(old, new).any(conflict) {
        return Err(io::Error::other(UiIssue::new("STORAGE_DIRECTORIES_OVERLAP", "新旧数据目录相互嵌套，请选择单独的目标目录")));
    }
    Ok(())
}
