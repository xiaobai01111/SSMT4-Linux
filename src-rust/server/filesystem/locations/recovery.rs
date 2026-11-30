//! 保存已发布的选择和实际目录身份，不把旧索引或迁移计划当成写入指令。

use super::{Choices, State, check_development_layouts, control, defaults, transfer, user_dir};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Identity {
    device: u64,
    inode: u64,
    birth: Option<(u64, u32)>,
}

impl Identity {
    fn for_directory(path: &Path, role: &str) -> io::Result<Self> {
        Self::measure(path).map_err(|error| io::Error::new(error.kind(), format!("{role}目录不可核验：{error}")))
    }

    fn measure(path: &Path) -> io::Result<Self> {
        // 打开的是原目录，不跟随链接，也不在离线卷的挂载点下创建目录。
        let info = user_dir::open_existing(path)?.metadata()?;
        // 不支持创建时间的文件系统仍用设备号与 inode；读取时间真正失败则不能认可该目录。
        let birth = match info.created() {
            Ok(time) => {
                let stamp = time.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
                Some((stamp.as_secs(), stamp.subsec_nanos()))
            }
            Err(error) if error.kind() == io::ErrorKind::Unsupported => None,
            Err(error) => return Err(error),
        };
        Ok(Self { device: info.dev(), inode: info.ino(), birth })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Layout {
    format_version: u32,
    data: Option<PathBuf>,
    config: Option<PathBuf>,
    data_identity: Identity,
    config_identity: Identity,
}

pub(super) fn project(home: &Path, choices: &Choices) -> io::Result<Option<Value>> {
    let paths = choices.resolve(home);
    transfer::validate_layout(home, &paths)?;
    check_development_layouts(&[&paths])?;
    // 只有默认路径在初始化前可暂时缺失，用户选定的外部卷离线要保留独立错误。
    let read = |path: &Path, role: &str| match Identity::for_directory(path, role) {
        Ok(identity) => Ok(Some(identity)),
        Err(error) if error.kind() == io::ErrorKind::NotFound && paths == defaults(home) => Ok(None),
        Err(error) => Err(error),
    };
    let data = read(&paths.data, "数据")?;
    let config = read(&paths.config, "配置")?;
    let (Some(data_identity), Some(config_identity)) = (data, config) else {
        // 初次启动时默认目录尚未初始化；已有基线仍会报告该项缺失。
        return Ok(None);
    };
    let record = Layout {
        format_version: 1,
        // 继承默认路径与显式指定同一路径是两种偏好，保存原选项，不把解析结果写成选择。
        data: choices.data.as_ref().map(|path| path.components().collect()),
        config: choices.config.as_ref().map(|path| path.components().collect()),
        data_identity,
        config_identity,
    };
    Ok(Some(serde_json::to_value(record)?))
}

/// 在索引锁内外均可读；普通写者以原子替换发布索引。
pub(crate) fn capture_active() -> io::Result<Option<Value>> {
    let home = user_dir::storage_base()?;
    let state = control::stored_state(&home)?;
    project(&home, &state.active)
}

// 索引无法解析时仍可用原字节检测从用户确认到实际发布之间的变化。
pub(crate) fn witness_active() -> io::Result<String> {
    control::index_witness(&control::open_directory(&user_dir::storage_base()?)?)
}

fn verified_choices(home: &Path, value: &Value) -> io::Result<Choices> {
    let record = Layout::deserialize(value)?;
    if record.format_version != 1 {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "未知的存储位置恢复格式"));
    }
    let choices = Choices { data: record.data, config: record.config, ..Choices::default() };
    let paths = choices.resolve(home);
    transfer::validate_layout(home, &paths)?;
    check_development_layouts(&[&paths])?;
    if Identity::for_directory(&paths.data, "原数据")? != record.data_identity
        || Identity::for_directory(&paths.config, "原配置")? != record.config_identity
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "原存储卷或目录已更换"));
    }
    Ok(choices)
}

fn replacement(home: &Path, value: &Value, preserve_invalid: bool) -> io::Result<State> {
    let choices = verified_choices(home, value)?;
    let mut state = match control::stored_state(home) {
        Ok(state) => state,
        // 无法解析的索引由发布步骤完整保留，绝不从里面猜测待办计划。
        Err(_) if preserve_invalid => State::default(),
        Err(error) => return Err(error),
    };
    // 旧计划以另一套源目录为前提时不能跨接到刚确认的恢复目标。
    if state.pending.is_some() && state.active.resolve(home) != choices.resolve(home) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "请先取消基于其他存储位置的迁移待办"));
    }
    state.active = choices;
    state.clear_error();
    Ok(state)
}

pub(crate) fn check_recovery(value: &Value) -> io::Result<()> {
    let home = user_dir::storage_base()?;
    match control::open_directory(&home) {
        Ok(directory) => {
            control::restorable_index(&directory)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    replacement(&home, value, true).map(|_| ())
}

/// 调用者已持索引锁和独占会话租约；只发布索引，不触碰原卷内容。
pub(crate) fn restore_active(value: &Value, witness: Option<&str>) -> io::Result<()> {
    let home = user_dir::storage_base()?;
    let state = replacement(&home, value, witness.is_some())?;
    // 控制目录不从恢复载荷取；只向当前环境的固定控制目录发布。
    let directory = control::open_directory(&home)?;
    control::restore_index(&directory, &state, witness)?;
    // 发布后再读活动布局；挂载在写入后被更换也不能被标记为恢复成功。
    if capture_active()?.as_ref() != Some(value) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "发布后存储位置或目录身份已更换"));
    }
    Ok(())
}
