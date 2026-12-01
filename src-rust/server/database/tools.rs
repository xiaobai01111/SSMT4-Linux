//! 数据库命令只操作已选环境的活动布局，不启动桌面或加载全局配置。
//! 参数校验、布局选择与租约取得发生在 SQLite 打开之前。
//! 维护命令不应用待迁移的存储位置，只使用已经发布的活动配置目录。
//! 只读操作不调用建库路径；修改操作仍使用应用本身的迁移器。

use super::{Database, DatabaseError, DatabaseResult, connection, migration};
use crate::server::{
    config::{DATABASE_FILE, database_file_exists},
    development,
    filesystem::{UserDirs, locations, open_existing},
};
#[cfg(ssmt4_database_dev)]
mod onboarding;
#[cfg(ssmt4_database_dev)]
mod reset;
#[cfg(ssmt4_database_dev)]
pub use onboarding::ui_onboarding;
use rusqlite::{Connection, OpenFlags};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Write},
    path::Path,
};

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
enum Action {
    Status,
    Verify,
    Migrate,
    #[cfg(ssmt4_database_dev)]
    Reset,
}

// 发布构建的命令表不包含开发入口。
// 所有别名共用同一参数验证，只有重置额外消费显式确认。
// 发布与开发入口共用动作，真正变更的是目录租约和构建时选定的迁移清单。
const COMMANDS: &[(&str, (Action, bool))] = &[
    ("status", (Action::Status, false)),
    ("verify", (Action::Verify, false)),
    ("migrate", (Action::Migrate, false)),
    #[cfg(ssmt4_database_dev)]
    ("dev-status", (Action::Status, true)),
    #[cfg(ssmt4_database_dev)]
    ("dev-verify", (Action::Verify, true)),
    #[cfg(ssmt4_database_dev)]
    ("dev-migrate", (Action::Migrate, true)),
    #[cfg(ssmt4_database_dev)]
    ("dev-reset", (Action::Reset, true)),
];

pub const DATABASE_USAGE: &[&str] = &[
    "SSMT4-Linux db <status|verify|migrate>",
    #[cfg(ssmt4_database_dev)]
    "SSMT4-Linux db <dev-status|dev-verify|dev-migrate>",
    #[cfg(ssmt4_database_dev)]
    "SSMT4-Linux db dev-reset --confirm",
];

fn parse(mut args: impl Iterator<Item = OsString>) -> io::Result<(Action, bool)> {
    fn usage() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, format!("用法：\n  {}", DATABASE_USAGE.join("\n  ")))
    }

    let name = args.next().ok_or_else(usage)?;
    let command = COMMANDS.iter().find(|(command, _)| name == *command).map(|(_, action)| *action).ok_or_else(usage)?;
    #[cfg(ssmt4_database_dev)]
    // 即使确认正确，也不接受任何用户提供的数据库路径。
    if matches!(command.0, Action::Reset) && !args.next().is_some_and(|arg| arg == "--confirm") {
        return Err(usage());
    }
    if args.next().is_some() {
        return Err(usage());
    }
    Ok(command)
}

pub fn database_command(args: impl Iterator<Item = OsString>, out: impl Write) -> io::Result<()> {
    // 参数校验先于任何布局选定或初始化。
    let command = parse(args)?;
    let (action, develop) = command;
    // 生产命令必须覆盖可能来自开发桌面的继承环境。
    development::select_desktop_resources(develop)?;
    #[cfg(ssmt4_database_dev)]
    if develop {
        // 重置替换活动 inode，必须独占桌面和助手共享的布局。
        let reset = matches!(action, Action::Reset);
        return locations::with_development_database(reset, |dirs| run(dirs, command, out)).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                io::Error::new(error.kind(), format!("请关闭使用存储目录的桌面或助手后重试：{error}"))
            } else {
                error
            }
        });
    }
    // 不激活待处理的布局迁移；维护命令只操作本次固定的活动目录。
    let _lease = locations::storage_session(false)?;
    run(UserDirs::current()?, (action, develop), out)
}

fn run(dirs: UserDirs, (action, develop): (Action, bool), mut out: impl Write) -> io::Result<()> {
    let config = dirs.config_dir();
    let path = config.join(DATABASE_FILE);
    // 只有显式的修改动作可补建默认配置目录。
    let writer = !matches!(action, Action::Status | Action::Verify);
    let directory = config_directory(&dirs, &config, writer)?;
    // 缺少配置根与缺少主库都可以报告状态，但已存在的日志仍须核对。
    let found = directory.as_ref().map(|dir| database_file_exists(dir, develop)).transpose()?.unwrap_or(false);
    let (mode, migrate) = names(develop);
    // 即使数据库不存在，状态也能说明将使用哪个布局和迁移清单。
    writeln!(out, "mode: {mode}\ndatabase: {}", path.display())?;
    match action {
        Action::Status => status(&path, found, out),
        Action::Verify => verify(&path, (found, migrate), out),
        Action::Migrate => {
            // 输出成功前显式关闭连接，让 SQLite 写入和关闭错误传给调用者。
            Database::open_at(&path).and_then(Database::shutdown).map_err(io::Error::other)?;
            writeln!(out, "migrate: ok")
        }
        #[cfg(ssmt4_database_dev)]
        Action::Reset => reset::publish((&path, directory.as_ref().expect("已打开写入目录")), found, out),
    }
}

// 错误中的迁移建议必须指向与当前布局相同的入口。
fn names(develop: bool) -> (&'static str, &'static str) {
    if develop { ("development", "dev-migrate") } else { ("production", "migrate") }
}

fn status(path: &Path, found: bool, out: impl Write) -> io::Result<()> {
    // 缺少主库不是状态错误；仍能报告目标版本及待执行脚本。
    if found {
        inspect(path, |db| migration::status(Some(db), out)).map_err(io::Error::other)
    } else {
        migration::status(None, out).map_err(io::Error::other)
    }
}

fn verify(path: &Path, (found, migrate): (bool, &str), mut out: impl Write) -> io::Result<()> {
    if !found {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("数据库不存在；请先运行 SSMT4-Linux db {migrate}")));
    }
    let version = inspect(path, migration::verify_snapshot).map_err(io::Error::other)?;
    writeln!(out, "verify: ok (V{version})")
}

fn config_directory(dirs: &UserDirs, config: &Path, writer: bool) -> io::Result<Option<File>> {
    if writer {
        // 复用活动布局的创建约束；离线的自定义存储不会被当作新目录。
        return dirs.open_config_dir(&dirs.open_data_dir()?).map(Some);
    }
    // 状态和校验使用真实存储路径，但不会为了读取而创建配置目录。
    match open_existing(config) {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn inspect<T>(path: &Path, work: impl FnOnce(&Connection) -> DatabaseResult<T>) -> DatabaseResult<T> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut db = Connection::open_with_flags(path, flags).map_err(|error| DatabaseError::at_file("只读打开数据库", path, error))?;
    // 在同一个只读事务中核对迁移历史与结构，避免并发迁移导致两次观察不一致。
    let snapshot = db.transaction();
    let tx = snapshot.map_err(|error| DatabaseError::at_file("取得只读数据库快照", path, error))?;
    let result = work(&tx)?;
    // 检查不提交任何事务；结束快照后才能显式关闭文件。
    let closed_snapshot = tx.rollback();
    closed_snapshot.map_err(|error| DatabaseError::at_file("结束只读数据库快照", path, error))?;
    connection::close_file(db)?;
    Ok(result)
}

#[cfg(test)]
// 单独覆盖参数表，避免测试在错误分支意外选定进程全局布局。
// 测试不应污染并行用例使用的进程级工作树选择。
mod tests {
    use super::*;

    #[test]
    fn database_arguments_are_validated_before_selecting_storage() {
        let args = |items: &[&str]| parse(items.iter().map(OsString::from));
        assert_eq!(args(&["status"]).unwrap(), (Action::Status, false));
        assert!(args(&["migrate", "extra"]).is_err());
        assert!(args(&["dev-reset"]).is_err());
        assert!(args(&["dev-reset", "--confirm", "/other"]).is_err());
        #[cfg(ssmt4_database_dev)]
        assert_eq!(args(&["dev-reset", "--confirm"]).unwrap(), (Action::Reset, true));
        #[cfg(not(ssmt4_database_dev))]
        assert!(args(&["dev-reset", "--confirm"]).is_err());
    }
}
