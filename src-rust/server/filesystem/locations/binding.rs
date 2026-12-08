//! 根授权以打开的目录和稳定卷为依据；路径相同不等于授权仍然有效。

use super::{INDEX, Paths, State, control, defaults, user_dir};
use crate::{
    UiIssue,
    server::{
        filesystem::{descriptor, mount_id, volume},
        metadata,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

// 此记录在业务树之外，不能因活动索引损坏或业务根迁移而清除。
pub(super) const ISSUED: &str = "root-binding-issued";

// 公开诊断只包含角色；路径可能泄漏个人目录名。
fn issue((code, kind): (&'static str, io::ErrorKind), role: &str, reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(kind, UiIssue::new(code, format!("存储目录无法授权：{reason}")).param("role", role.to_owned()))
}

// 对象变化、证据不足和暂时无法访问分别对应不同的恢复动作。
pub(super) fn changed(role: &str, _path: &Path) -> io::Error {
    issue(("STORAGE_VOLUME_CHANGED", io::ErrorKind::InvalidData), role, "不再是登记的原卷或原目录")
}

pub(super) fn unverified(role: &str, _path: &Path, reason: &str) -> io::Error {
    issue(("STORAGE_VOLUME_UNVERIFIED", io::ErrorKind::Unsupported), role, reason)
}

pub(super) fn inaccessible(role: &str, path: &Path, error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::NotADirectory || error.raw_os_error() == Some(libc::ELOOP) {
        return changed(role, path);
    }
    // 卷错误码保留给存储界面，目录使用方仍能区分权限不足与离线。
    let cause = error.kind();
    let kind = if cause == io::ErrorKind::PermissionDenied { cause } else { io::ErrorKind::NotConnected };
    issue(("STORAGE_VOLUME_UNAVAILABLE", kind), role, cause)
}

pub(super) fn open_directory(role: &str, path: &Path) -> io::Result<File> {
    user_dir::open_existing(path).map_err(|error| inaccessible(role, path, error))
}

// 绑定挂载可暴露同一设备和 inode，但不是原先授权的目录入口。
pub(super) fn same(left: &File, right: &File) -> io::Result<bool> {
    let (left_meta, right_meta) = (left.metadata()?, right.metadata()?);
    Ok((left_meta.dev(), left_meta.ino()) == (right_meta.dev(), right_meta.ino()) && mount_id(left)? == mount_id(right)?)
}

// 稳定卷标识新增前的凭据仍可解析；缺失卷字段不等于默认卷。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Identity {
    pub device: u64,
    inode: u64,
    birth: Option<(u64, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
}

impl Identity {
    // 所有取证错误由角色统一分类，已有结构化卷错误仍原样透出。
    pub(super) fn measure(directory: &File, role: &str, path: &Path) -> io::Result<Self> {
        Self::read_evidence(directory, role, path).map_err(|error| evidence_error(role, path, error))
    }

    fn read_evidence(directory: &File, role: &str, path: &Path) -> io::Result<Self> {
        let info = directory.metadata()?;
        // 部分文件系统不报告出生时间；只有明确不支持才省略此证据。
        let birth = match info.created() {
            Ok(time) => {
                let stamp = time.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
                Some((stamp.as_secs(), stamp.subsec_nanos()))
            }
            Err(error) if error.kind() == io::ErrorKind::Unsupported => None,
            Err(error) => return Err(error),
        };
        let volume = volume::identify(directory).map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                inaccessible(role, path, error)
            } else {
                unverified(role, path, "无法读取稳定卷身份")
            }
        })?;
        Ok(Self { device: info.dev(), inode: info.ino(), birth, volume: Some(volume) })
    }

    pub(super) fn check(&self, found: &Self, (role, path): (&str, &Path), old_device_proved: bool) -> io::Result<()> {
        // 只有旧凭据才依赖设备号；已有稳定卷的凭据绝不能被设备号替代。
        let volume_matches = match &self.volume {
            Some(volume) => found.volume.as_ref() == Some(volume),
            None => self.device == found.device || old_device_proved,
        };
        if !volume_matches || self.inode != found.inode || (self.birth.is_some() && self.birth != found.birth) {
            return Err(changed(role, path));
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BoundRoot {
    pub path: PathBuf,
    pub identity: Identity,
    // 已签发的 v1 凭据投影必须保持原字节，稳定卷身份另存在固定索引。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy_projection: bool,
}

impl BoundRoot {
    pub(super) fn measure(path: &Path, directory: &File, role: &str) -> io::Result<Self> {
        Ok(Self { path: path.to_owned(), identity: Identity::measure(directory, role, path)?, legacy_projection: false })
    }

    // 先拒绝越出登记路径或缺少见证的请求，不用现场测量来补发凭据。
    pub(super) fn check(&self, path: &Path, directory: &File, role: &str) -> io::Result<()> {
        if self.path != path {
            return Err(changed(role, path));
        }
        if self.identity.volume.is_none() {
            return Err(unverified(role, path, "没有稳定卷见证"));
        }
        let found = Identity::measure(directory, role, path)?;
        self.identity.check(&found, (role, path), false)
    }

    pub(super) fn open_verified(&self, path: &Path, role: &str) -> io::Result<File> {
        let directory = open_directory(role, path)?;
        self.check(path, &directory, role)?;
        Ok(directory)
    }

    // 旧投影只用于比较与序列化；实际授权总是读取完整绑定。
    pub(super) fn projected(&self) -> Identity {
        let mut identity = self.identity.clone();
        if self.legacy_projection {
            identity.volume = None;
        }
        identity
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Roots {
    pub data: BoundRoot,
    pub config: BoundRoot,
}

impl Roots {
    // 数据和配置必须作为一对打开时，始终先核验数据再处理配置。
    pub(super) fn open_verified(&self, paths: &Paths, inherits: bool) -> io::Result<(File, File)> {
        let data = self.data.open_verified(&paths.data, "data")?;
        let config = self.config(paths, Some(&data), inherits)?;
        Ok((data, config))
    }

    // 继承配置必须从已授权的数据根打开，不能用第二次绝对路径解析代替。
    pub(super) fn config(&self, paths: &Paths, data: Option<&File>, inherits: bool) -> io::Result<File> {
        let name = Path::new(user_dir::CONFIG);
        if !inherits {
            return self.config.open_verified(&paths.config, "config");
        }
        let owned;
        let data = match data {
            Some(data) => {
                self.data.check(&paths.data, data, "data")?;
                data
            }
            None => {
                owned = self.data.open_verified(&paths.data, "data")?;
                &owned
            }
        };
        let config = user_dir::open_existing_child(data, name).map_err(|error| inaccessible("config", &paths.config, error))?;
        self.config.check(&paths.config, &config, "config")?;
        Ok(config)
    }
}

// 传入的路径来自调用方快照，签发权限前必须与固定索引再核对一次。
pub(super) fn lookup<T>(paths: &Paths, role: &str, verify: impl FnOnce(&Roots, bool) -> io::Result<T>) -> io::Result<T> {
    let home = paths.logs.parent().and_then(Path::parent).expect("固定日志位于默认数据根");
    let path = if role == "data" { &paths.data } else { &paths.config };
    // 默认日志的父目录决定固定索引位置，自定义业务路径不得参与定位索引。
    let state = control::stored_state(home).map_err(|error| evidence_error(role, path, error))?;
    let active = state.active.resolve(home);
    let inherits = state.active.config.is_none();
    let matches =
        if role == "data" { active.data == paths.data } else { active.config == paths.config && (!inherits || active.data == paths.data) };
    if !matches {
        return Err(changed(role, path));
    }
    let roots = state.roots.as_ref().ok_or_else(|| unverified(role, path, "固定索引没有已认证的活动布局"))?;
    verify(roots, inherits)
}

// 取证与授权失败通常对应不同的用户操作，不合并为普通 I/O 失败。
pub(super) fn evidence_error(role: &str, path: &Path, error: io::Error) -> io::Error {
    if UiIssue::from_io(&error).is_some() {
        return error;
    }
    match error.kind() {
        io::ErrorKind::PermissionDenied
        | io::ErrorKind::NotConnected
        | io::ErrorKind::TimedOut
        | io::ErrorKind::NotFound
        | io::ErrorKind::NotADirectory => inaccessible(role, path, error),
        io::ErrorKind::AlreadyExists => changed(role, path),
        _ => unverified(role, path, "没有可用的可信布局证据"),
    }
}

// 判断标识是否存在，不沿链接检查内容；即使坏标识也能阻止首次初始化。
fn present(directory: &File, name: &str) -> io::Result<bool> {
    match fs::symlink_metadata(descriptor(directory).join(name)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn issued(control: Option<&File>) -> io::Result<bool> {
    control.map_or(Ok(false), |dir| present(dir, ISSUED))
}

/// 没有控制记录不等于首次启动，只接受从未写入业务数据的默认布局。
pub(super) fn first_use(home: &Path, state: &State, control: Option<&File>) -> io::Result<bool> {
    if state.roots.is_some() || state.active.resolve(home) != defaults(home) || state.pending.is_some() || issued(control)? {
        return Ok(false);
    }
    if let Some(control) = control
        && !only_session_entries(control)?
    {
        return Ok(false);
    }
    let paths = defaults(home);
    let data = match user_dir::open_existing(&paths.data) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        result => result?,
    };
    if !only_default_directories(&data)? {
        return Ok(false);
    }
    default_config_unused(&data)
}

// 默认配置目录即使存在也须为空；任何打开失败（缺失除外）都保留系统错误。
fn default_config_unused(data: &File) -> io::Result<bool> {
    match user_dir::open_existing_child(data, Path::new(user_dir::CONFIG)) {
        Ok(config) => Ok(fs::read_dir(descriptor(&config))?.next().transpose()?.is_none()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

// 启动与会话锁可早于索引创建，不代表已有业务布局。
fn only_session_entries(control: &File) -> io::Result<bool> {
    for entry in fs::read_dir(descriptor(control))? {
        if !matches!(entry?.file_name().to_str(), Some("sessions" | "startup")) {
            return Ok(false);
        }
    }
    Ok(true)
}

// 默认根可能已有固定日志；陌生条目或同名链接都不能当作空白安装。
fn only_default_directories(data: &File) -> io::Result<bool> {
    for entry in fs::read_dir(descriptor(data))? {
        let entry = entry?;
        if !matches!(entry.file_name().to_str(), Some(INDEX | user_dir::LOGS | user_dir::CONFIG)) || !entry.file_type()?.is_dir() {
            return Ok(false);
        }
    }
    Ok(true)
}

// 一旦签发过新索引就不得用旧恢复点回退授权，即使索引内容缺失。
pub(super) fn legacy(home: &Path, state: &State, dir: Option<&File>) -> io::Result<Option<Roots>> {
    let paths = state.active.resolve(home);
    if issued(dir)? {
        return Ok(None);
    }
    let Some(value) = metadata::layout::trusted_for_binding().map_err(|error| evidence_error("layout", &paths.data, error))? else {
        return Ok(None);
    };
    // 必须证明旧凭据恰好指向当前活动选择，才可升级其卷绑定。
    let (choices, roots) =
        super::recovery::verify_layout(home, &value, Some(state)).map_err(|error| evidence_error("layout", &paths.data, error))?;
    if choices.resolve(home) != paths {
        return Err(changed("layout", &paths.data));
    }
    Ok(Some(roots))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::filesystem::locations::{authorized_config, authorized_data};

    // 测试中仍经真实写者签发，并在目录替换期间保留固定索引锁。
    fn initialized(home: &Path) -> io::Result<(Paths, control::Control)> {
        let paths = defaults(home);
        let control = control::Control::at(home.to_owned())?;
        drop(control.writer_session()?);
        Ok((paths, control))
    }

    // 同名空目录模拟换入的对象；归档保留原件以验证未被误伤。
    fn replace_directory(path: &Path, original: &Path) -> io::Result<()> {
        let archived = fs::rename(path, original);
        archived?;
        fs::create_dir(path)
    }

    // 原配置与数据根的授权相互独立，丢失其一不撤回已交付的句柄。
    #[test]
    fn replaced_config_is_not_granted_write_authority() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let (paths, _control) = initialized(home.path())?;
        let held_data = authorized_data(&paths)?;
        let held_config = authorized_config(&paths, Some(&held_data))?;
        let archived = paths.data.join("original-config");
        replace_directory(&paths.config, &archived)?;
        let error = authorized_config(&paths, Some(&held_data)).unwrap_err();
        assert_eq!(UiIssue::from_io(&error).unwrap().code, "STORAGE_VOLUME_CHANGED");
        assert!(same(&authorized_data(&paths)?, &held_data)?);
        // 已签发的旧句柄仍然指向原目录，不会跟随被换入的公开名字。
        let saved = fs::write(descriptor(&held_config).join("original-only"), b"kept");
        saved?;
        let body = fs::read(archived.join("original-only"))?;
        assert_eq!(body, b"kept");
        assert!(fs::read_dir(&paths.config)?.next().is_none());
        Ok(())
    }

    // 重启后设备号可以变化，但相同设备号不能掩盖卷身份变化。
    #[test]
    fn replay_checks_stable_volume_before_accepting_a_saved_device_alias() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path();
        let original = open_directory("data", path)?;
        let mut authority = BoundRoot::measure(path, &original, "data")?;
        authority.identity.device ^= 1;
        assert!(same(&authority.open_verified(path, "data")?, &original)?);
        authority.identity.volume = Some("different-volume".into());
        let error = authority.open_verified(path, "data").unwrap_err();
        assert_eq!(UiIssue::from_io(&error).unwrap().code, "STORAGE_VOLUME_CHANGED");
        Ok(())
    }

    // 迁移失败应先确认原布局仍可使用，再尝试检查被替换的目标。
    #[test]
    fn expired_source_and_destination_plans_leave_roots_untouched() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let (paths, control) = initialized(home.path())?;
        let destination = home.path().join("destination");
        fs::create_dir(&destination)?;
        let mut state = control.state()?;
        state.schedule(home.path(), ("data", Some(&destination)))?;
        let id = state.pending.as_ref().unwrap().id.clone();
        control.save(&state)?;

        // 配置根被替换时在下载锁之前拒绝迁移，原目录仍可恢复。
        let original_config = paths.data.join("original");
        replace_directory(&paths.config, &original_config)?;
        drop(control.session(true)?);
        let denied = control.state()?;
        assert!(denied.pending.is_some());
        assert_eq!(denied.error_code.as_deref(), Some("STORAGE_VOLUME_CHANGED"));
        assert!(!paths.data.join("download.lock").exists());
        assert!(fs::read_dir(&destination)?.next().is_none());
        fs::remove_dir(&paths.config)?;
        let restored = fs::rename(&original_config, &paths.config);
        restored?;

        // 攻击者可复制文本标记，却无法借此伪造待办登记的目录身份。
        let original_destination = home.path().join("original-target");
        replace_directory(&destination, &original_destination)?;
        let forged = destination.join(super::super::archive::marker_name(&id));
        let forged_marker = fs::write(&forged, &id);
        forged_marker?;
        drop(control.session(true)?);
        let denied = control.state()?;
        assert!(denied.pending.is_some());
        assert_eq!(denied.error_code.as_deref(), Some("STORAGE_VOLUME_CHANGED"));
        assert!(!paths.data.join("download.lock").exists());
        assert_eq!(fs::read_to_string(&forged)?, id);
        assert_eq!(fs::read_dir(&destination)?.count(), 1);
        assert!(fs::read_dir(&original_destination)?.next().is_none());
        Ok(())
    }

    // 独立的签发标识防止索引删除后把空配置重新认成未使用布局。
    #[test]
    fn missing_issued_record_is_not_fresh_even_when_config_is_empty() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let (paths, control) = initialized(home.path())?;
        // 单独删除索引保留签发标记，故空配置也不能再次签发授权。
        let locations = paths.logs.with_file_name(INDEX);
        fs::remove_file(locations.join(super::super::FILE))?;
        drop(control.writer_session()?);
        let error = authorized_data(&paths).unwrap_err();
        assert_eq!(UiIssue::from_io(&error).unwrap().code, "STORAGE_VOLUME_UNVERIFIED");
        assert!(!locations.join(super::super::FILE).exists());
        Ok(())
    }
}
