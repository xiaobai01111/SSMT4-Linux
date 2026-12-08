//! 开发存储不得共享生产布局；路径前缀和目录身份分别拒绝嵌套与别名。

#[cfg(ssmt4_database_dev)]
use super::{Control, directory, storage_session};
use super::{Paths, defaults, raw_active, user_dir};
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

#[cfg(ssmt4_database_dev)]
pub(crate) fn with_development_database<T>(reset: bool, work: impl FnOnce(super::super::UserDirs) -> io::Result<T>) -> io::Result<T> {
    let home = user_dir::user_home()?;
    let worktree = user_dir::storage_base()?;
    // 即便生产索引尚未建立，也要先检查两种环境的默认根不会重合。
    check_layout_overlap(&defaults(&worktree), &defaults(&home))?;

    let run = || {
        // 不创建生产索引；已有索引的活动布局在操作期间不能切换。
        let _production_index = match directory::existing(&user_dir::open_existing(&home)?) {
            Ok(index) => {
                index.try_lock_shared().map_err(io::Error::from)?;
                Some(index)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        work(super::super::UserDirs::current()?)
    };
    if reset {
        Control::current()?.exclusive_writer(run)
    } else {
        // 非重置操作只需共享布局租约，不能执行排队的离线迁移。
        let _lease = storage_session(false)?;
        run()
    }
}

// 生产原始布局不得通过开发入口解析，否则比较会递归并失去模式隔离。
pub(super) fn check_layouts(layouts: &[&Paths]) -> io::Result<()> {
    if super::super::super::development::storage_resources()?.is_none() {
        return Ok(());
    }
    let home = user_dir::user_home()?;
    // 生产已自定义时仍须比较默认根，因为控制目录和日志固定在那里。
    let default = defaults(&home);
    for layout in layouts {
        check_layout_overlap(layout, &default)?;
    }
    let active = raw_active(&home)?;
    if active == default {
        return Ok(());
    }
    layouts.iter().try_for_each(|layout| check_layout_overlap(layout, &active))
}

// 路径还没建立时仍需检查其前缀；权限错误不当成目录缺失。
fn identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
    match fs::metadata(path) {
        Ok(info) => Ok(Some((info.dev(), info.ino()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 先检查开发根是否可读取，再按数据、配置顺序比较其与生产根的关系。
fn check_layout_overlap(development: &Paths, production: &Paths) -> io::Result<()> {
    for dev in [&development.data, &development.config] {
        check_path_overlap(dev, production)?;
    }
    Ok(())
}

fn check_path_overlap(dev: &Path, production: &Paths) -> io::Result<()> {
    let dev_identity = identity(dev)?;
    for prod in [&production.data, &production.config] {
        if dev.starts_with(prod) || prod.starts_with(dev) || (dev_identity.is_some() && dev_identity == identity(prod)?) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("开发存储 {} 与生产存储 {} 重叠；请为开发工作树选择独立目录", dev.display(), prod.display()),
            ));
        }
    }
    Ok(())
}
