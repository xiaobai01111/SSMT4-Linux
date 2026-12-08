//! 恢复凭据保留已发布的选择，而不是按现场路径重新签发身份。

use super::{
    Choices, Paths, State,
    binding::{self, BoundRoot, Identity, Roots},
    check_development_layouts, control, layout, user_dir,
};
use crate::server::{
    filesystem::{mount_id, storage_volume},
    metadata,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Layout {
    format_version: u32,
    data: Option<PathBuf>,
    config: Option<PathBuf>,
    data_identity: Identity,
    config_identity: Identity,
}

// 投影继续使用签发时的字段与路径表示，不能以现场设备号替换旧凭据。
pub(super) fn project(choices: &Choices, roots: &Roots) -> io::Result<Value> {
    Ok(serde_json::to_value(Layout {
        format_version: 1,
        data: choices.data.as_ref().map(|path| path.components().collect()),
        config: choices.config.as_ref().map(|path| path.components().collect()),
        data_identity: roots.data.projected(),
        config_identity: roots.config.projected(),
    })?)
}

/// 在索引锁内外均可读；不把未认证的目录投影为可接受的现场。
pub(crate) fn capture_active() -> io::Result<Option<Value>> {
    let home = user_dir::storage_base()?;
    let state = control::stored_state(&home)?;
    let directory = control::existing_optional(&home)?;
    let paths = state.active.resolve(&home);
    layout::validate_layout(&home, &paths)?;
    check_development_layouts(&[&paths])?;
    let legacy;
    let roots = if let Some(roots) = &state.roots {
        roots
    } else {
        legacy = capture_unbound(&home, &state, directory.as_ref())?;
        let Some(roots) = &legacy else { return Ok(None) };
        roots
    };
    roots.open_verified(&paths, state.active.config.is_none())?;
    project(&state.active, roots).map(Some)
}

fn capture_unbound(home: &Path, state: &State, directory: Option<&File>) -> io::Result<Option<Roots>> {
    // 缺失没有可接受的现场，也没有可绑定的破损文件字节。
    if binding::issued(directory)? && !control::has_index(directory)? {
        return Ok(None);
    }
    let roots = binding::legacy(home, state, directory)?;
    if roots.is_some() || binding::first_use(home, state, directory)? {
        return Ok(roots);
    }
    Err(binding::unverified("layout", &state.active.resolve(home).data, "没有可信布局"))
}

// 索引无法解析时仍可用原字节检测从用户确认到实际发布之间的变化。
pub(crate) fn witness_active() -> io::Result<String> {
    control::index_witness(&control::open_directory(&user_dir::storage_base()?)?)
}

// 旧设备号只可由已签发的固定布局、下载卷，或位于同一挂载的固定恢复库解释。
fn old_device(path: &Path, data: &File, device: u64) -> io::Result<bool> {
    if let Some(devices) = storage_volume::registered_devices(path, data)?
        && devices.contains(&device)
    {
        return Ok(true);
    }
    Ok(metadata::registered_download_device(path, data)? == Some(device))
}

// 固定凭据必须与请求的角色、路径及当前打开的目录一致，才能解释旧设备号。
struct RootEvidence<'a> {
    file: &'a File,
    location: (&'a str, &'a Path),
    fixed: Option<&'a BoundRoot>,
}

impl RootEvidence<'_> {
    fn verify(&self, mut expected: Identity, prove: impl FnOnce() -> io::Result<bool>) -> io::Result<BoundRoot> {
        let (role, path) = self.location;
        let found = Identity::measure(self.file, role, path)?;
        let legacy = expected.volume.is_none();
        let renumbered = legacy && expected.device != found.device;
        if renumbered {
            // 只有 inode 与出生时间都符合旧记录后，才尝试证明旧设备号。
            expected.check(&found, self.location, true)?;
            self.check_old_device(&expected, prove)?;
        }
        expected.check(&found, self.location, renumbered)?;
        // 持久化实测稳定卷，但不改变旧凭据上的设备号。
        expected.volume = found.volume;
        Ok(BoundRoot { path: path.to_owned(), identity: expected, legacy_projection: legacy })
    }

    fn check_old_device(&self, expected: &Identity, prove: impl FnOnce() -> io::Result<bool>) -> io::Result<()> {
        let (role, path) = self.location;
        if let Some(fixed) = self.fixed.filter(|root| root.path == path && &root.projected() == expected) {
            return fixed.check(path, self.file, role);
        }
        if !prove().map_err(|error| binding::evidence_error(role, path, error))? {
            return Err(binding::unverified(role, path, "旧设备号缺少独立卷证据"));
        }
        Ok(())
    }

    // 继承配置也只有在同一挂载且旧设备号相符时才能使用数据根的见证。
    fn verify_config(&self, expected: Identity, inherits: bool, (data, root): (&File, &BoundRoot)) -> io::Result<BoundRoot> {
        let config_device = expected.device;
        self.verify(expected, || {
            if !shared_device(inherits, (data, self.file), (root.identity.device, config_device))? {
                return Ok(false);
            }
            old_device(&root.path, data, config_device)
        })
    }
}

fn recovery_config(paths: &Paths, data: &File, inherits: bool) -> io::Result<File> {
    if !inherits {
        return binding::open_directory("config", &paths.config);
    }
    user_dir::open_existing_child(data, Path::new(user_dir::CONFIG)).map_err(|error| binding::inaccessible("config", &paths.config, error))
}

// 数据卷见证不能为独立配置挂载背书；条件次序决定何时读取挂载号。
fn shared_device(inherits: bool, (data, config): (&File, &File), (data_device, config_device): (u64, u64)) -> io::Result<bool> {
    Ok(inherits && mount_id(data)? == mount_id(config)? && data_device == config_device)
}

pub(super) fn verify_layout(home: &Path, value: &Value, state: Option<&State>) -> io::Result<(Choices, Roots)> {
    let saved = Layout::deserialize(value)?;
    if saved.format_version != 1 {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "未知的存储位置恢复格式"));
    }
    let choices = Choices { data: saved.data, config: saved.config, ..Choices::default() };
    let paths = choices.resolve(home);
    layout::validate_layout(home, &paths)?;
    check_development_layouts(&[&paths])?;
    // 使用继承的父句柄时，也先固定两根，再按数据、配置的顺序验证。
    let data = binding::open_directory("data", &paths.data)?;
    let inherits = choices.config.is_none();
    let config = recovery_config(&paths, &data, inherits)?;
    let fixed = state.and_then(|state| state.roots.as_ref());
    // 必须先证明数据根，配置旧设备号才可能借用该凭据。
    let data_device = saved.data_identity.device;
    let data_evidence = RootEvidence { file: &data, location: ("data", &paths.data), fixed: fixed.map(|root| &root.data) };
    let data_root = data_evidence.verify(saved.data_identity, || old_device(&paths.data, &data, data_device))?;
    let config_evidence = RootEvidence { file: &config, location: ("config", &paths.config), fixed: fixed.map(|root| &root.config) };
    let config_root = config_evidence.verify_config(saved.config_identity, inherits, (&data, &data_root))?;
    let roots = Roots { data: data_root, config: config_root };
    // 从公开路径再次打开，避免用检查期间已经脱离布局的目录提交恢复。
    roots.open_verified(&paths, inherits)?;
    Ok((choices, roots))
}

fn replacement(home: &Path, value: &Value, preserve_invalid: bool) -> io::Result<State> {
    let mut state = match control::stored_state(home) {
        Ok(state) => state,
        // 发布步骤会保留被用户确认的坏原件，不能从里面猜测待办计划。
        Err(error) if preserve_invalid && error.kind() == io::ErrorKind::InvalidData => State::default(),
        Err(error) => return Err(error),
    };
    // 待办仍依赖其源布局，恢复不能替换成一个基于不同来源的活动选择。
    let (choices, roots) = verify_layout(home, value, Some(&state))?;
    if state.pending.is_some() && state.active.resolve(home) != choices.resolve(home) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "请先取消基于其他存储位置的迁移待办"));
    }
    state.active = choices;
    state.roots = Some(roots);
    state.clear_error();
    Ok(state)
}

/// 返回索引实际所在的已核对目录；活动数据与配置根仅用于验证布局身份。
pub(crate) fn check_recovery(value: &Value) -> io::Result<Option<File>> {
    let home = user_dir::storage_base()?;
    let directory = control::existing_optional(&home)?;
    if let Some(directory) = &directory {
        control::restorable_index(directory)?;
    }
    replacement(&home, value, true)?;
    Ok(directory)
}

/// 调用者已持索引锁和独占会话租约；只发布索引，不触碰原卷内容。
pub(crate) fn restore_active(value: &Value, witness: Option<&str>, classify_write: impl Fn(io::Error) -> io::Error) -> io::Result<()> {
    let home = user_dir::storage_base()?;
    let state = replacement(&home, value, witness.is_some())?;
    let directory = control::open_directory(&home)?;
    control::restore_index(&directory, &state, (witness, classify_write))?;
    control::remember_binding(&directory)?;
    // 挂载在发布后被更换也不能被标记为恢复成功。
    if capture_active()?.as_ref() != Some(value) {
        return Err(binding::changed("layout", &state.active.resolve(&home).data));
    }
    Ok(())
}
