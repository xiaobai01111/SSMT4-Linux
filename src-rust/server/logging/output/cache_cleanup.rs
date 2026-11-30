//! 临时文件页只接入当前日志格式，不改变写者自己的归档或保留策略。

use super::{bundle, log_stem, maintenance::try_exclusive, open_private};
use crate::server::{
    cache_management::{Claim, Inventory, Observation, Owner, Reason, Release, Source, Stamp, Usage},
    filesystem::{descriptor, mount_id, open_fixed_logs_dir},
};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

pub(crate) fn cache_scan(root: &Path, dir: &File, found: &mut Inventory) -> io::Result<()> {
    // 共享目录锁使枚举与归档发布互斥；单卷锁区分正在写入与已关闭的文件。
    dir.lock_shared()?;
    let mount = mount_id(dir)?;
    for entry in fs::read_dir(descriptor(dir))? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        if current_format(&name) {
            collect((dir, root, mount), name, found)?;
        }
    }
    Ok(())
}

fn current_format(name: &str) -> bool {
    // 兼容读取的旧 gzip 和安装器原始日志不归当前日志存储协议管理。
    (!name.ends_with(".gz") && log_stem(name).is_some()) || bundle::is_name(name)
}
fn collect((dir, root, mount): (&File, &Path, u64), name: String, found: &mut Inventory) -> io::Result<()> {
    let Some(file) = open_log(dir, &name)? else {
        return Ok(());
    };
    let closed = try_exclusive(&file)?;
    // 保留期按给定文件的 mtime 计算，不按文件名日期或会话开始日计算。
    let stamp = Stamp::capture(&file)?;
    if stamp.mount != mount {
        return Err(io::Error::other("日志文件跨越挂载边界"));
    }
    let (usage, reason) = if closed {
        (Usage::Released(Some(stamp.modified)), Reason::known("cache.reason.logClosed", "日志文件已关闭"))
    } else {
        (Usage::InUse, Reason::known("cache.reason.logInUse", "日志文件正在使用"))
    };
    found.entries.push(Observation {
        path: root.join(&name),
        stamp,
        claim: Claim { owner: Owner { source: Source::Logs, task: None, label: "应用日志".into() }, key: name, usage, reason },
    });
    Ok(())
}

fn open_log(dir: &File, name: &str) -> io::Result<Option<File>> {
    // 文件已被轮转或管理员移走时不报错；权限等实际 I/O 错误仍交给调用方。
    match open_private(dir, name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(|(file, _)| Some(file)),
    }
}

pub(crate) fn cache_release(request: &Release<'_>) -> io::Result<bool> {
    let dir = open_fixed_logs_dir(false)?;
    // 独立日志可同时清理；共享目录锁仍排斥写者独占的轮转与归档。
    // 文件锁单独排斥正在写入的卷，不能等待活跃卷关闭。
    dir.lock_shared()?;
    let expected = request.expected;
    let Some(file) = open_log(&dir, &expected.claim.key)? else {
        return Ok(false);
    };
    if !try_exclusive(&file)? {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, crate::UiIssue::new("cache.reason.logInUse", "日志文件正在使用")));
    }
    // 解绑复核原路径、目录以及刚锁定的文件印记，并沿用缓存事务的中断恢复。
    request.unlink(expected, &dir, &file)
}
