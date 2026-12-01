//! 写者只在启动时读取持久策略；原始日志开关由每次新建的游戏会话读取。

use crate::server::{
    config::storage::replace,
    filesystem::{UserDirs, descriptor, open_existing},
    metadata::{self, configuration},
};
use rustix::fs::{Mode, OFlags, openat};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
    time::Duration,
};

// 策略有独立小文件；日志写者不需要打开数据库或等待它的迁移。
pub(in crate::server) const NAME: &str = "log-storage.json";
const MIB: u64 = 1024 * 1024;
const MAX_POLICY_BYTES: u64 = 4096;

// 零表示不启用对应限制；显式保存的策略不受默认值变更影响。
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in crate::server) struct StoragePolicy {
    pub enabled: bool,
    #[serde(rename = "maxFileMiB")]
    pub max_file_mib: u64,
    pub max_file_age_seconds: u64,
    #[serde(rename = "maxSessionMiB")]
    pub max_session_mib: u64,
    pub max_files: u64,
    #[serde(rename = "maxTotalMiB")]
    pub max_total_mib: u64,
    pub max_days: u64,
    pub compress: bool,
    // 关闭时保留旧策略的磁盘和恢复快照格式，旧快照无需改写。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub raw_game_capture: bool,
}

impl Default for StoragePolicy {
    // 缺失表示未设置过，不从旧诊断文件恢复可能删除日志的策略。
    fn default() -> Self {
        Self {
            enabled: true,
            max_file_mib: 20,
            max_file_age_seconds: 0,
            max_session_mib: 0,
            max_files: 10,
            max_total_mib: 512,
            max_days: 0,
            compress: true,
            raw_game_capture: false,
        }
    }
}

impl StoragePolicy {
    pub(in crate::server) fn validate(self) -> io::Result<Self> {
        // 上限同时约束单位换算和归档的最大解压量，Rust 不信任界面输入。
        let valid = self.max_file_mib <= 64
            && self.max_file_age_seconds <= 90 * 86_400
            && self.max_session_mib <= 65_536
            && self.max_files <= 1024
            && self.max_total_mib <= 65_536
            && self.max_days <= 365
            && (!self.compress || self.max_file_mib != 0);
        valid.then_some(self).ok_or_else(invalid)
    }

    pub fn load() -> io::Result<Self> {
        let dirs = UserDirs::current()?;
        match open_existing(&dirs.config_dir()) {
            Ok(dir) => Ok(Self::read_at(&dir)?.unwrap_or_default()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(self) -> io::Result<Self> {
        // 先校验参数再创建目录，拒绝请求不能改变用户存储。
        self.validate()?;
        let _layout = crate::server::filesystem::locations::storage_session(false)?;
        let dirs = UserDirs::current()?;
        let dir = dirs.open_config_dir(&dirs.open_data_dir()?)?;
        check_owner(&dir)?;
        // 与同一配置目录的写入串行；临时文件落盘后才替换旧策略。
        dir.lock()?;
        // 曾显式保存的默认值与从未保存不同；比较时不使用 load 的缺省策略。
        let change = if metadata::initialized()? {
            let before = Self::read_at(&dir)?.map(Self::recovery_value);
            let after = self.recovery_value();
            if before.as_ref() == Some(&after) {
                return Ok(self);
            }
            metadata::prepare_change((configuration::LOG, "policy"), before.as_ref(), Some(&after))?
        } else {
            None
        };
        self.write_at(&dir)?;
        // 提交后只回读已发布值，回执失败不重新替换活动策略。
        if change.is_some() {
            Self::read_at(&dir)
                .and_then(|actual| metadata::finish(change, actual.map(Self::recovery_value).as_ref()))
                .map_err(metadata::unprotected)?;
        }
        Ok(self)
    }

    pub(super) fn control_value(self) -> serde_json::Value {
        let mut value = serde_json::json!(self);
        // 界面总是收到明确的布尔值，旧磁盘快照则省略关闭值。
        value["rawGameCapture"] = self.raw_game_capture.into();
        value
    }

    // 恢复快照带独立的格式版本，避免把裸策略当成可回放的配置。
    pub(in crate::server) fn recovery_value(self) -> serde_json::Value {
        serde_json::json!({ "formatVersion": 1, "policy": self })
    }

    pub(in crate::server) fn write_at(self, dir: &File) -> io::Result<()> {
        check_owner(dir)?;
        replace(&descriptor(dir).join(NAME), &serde_json::to_string(&self)?)?;
        // 替换后还要同步目录项，否则断电可能使已确认的策略回到旧版本。
        dir.sync_all().map_err(metadata::unprotected)
    }

    pub(in crate::server) fn read_at(dir: &File) -> io::Result<Option<Self>> {
        let text = match read_policy(dir) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        serde_json::from_str::<Self>(&text).map_err(|_| invalid())?.validate().map(Some)
    }

    // 写端按实际字节计数；界面和协议只交换 MiB。
    pub fn max_file_bytes(self) -> u64 {
        self.max_file_mib * MIB
    }
    pub fn max_session_bytes(self) -> u64 {
        self.max_session_mib * MIB
    }
    pub fn max_total_bytes(self) -> u64 {
        self.max_total_mib * MIB
    }
    pub fn max_files(self) -> u64 {
        self.max_files
    }
    pub fn max_days(self) -> u64 {
        self.max_days
    }
    pub fn max_file_age(self) -> Duration {
        Duration::from_secs(self.max_file_age_seconds)
    }

    pub fn has_limits(self) -> bool {
        // 只有自定义文本策略没有任何限制时，写入可以跳过分卷计算。
        self.max_total_mib != 0
            || self.max_files != 0
            || self.max_days != 0
            || self.max_file_mib != 0
            || self.max_session_mib != 0
            || self.max_file_age_seconds != 0
    }
}

// 读取不初始化配置目录或数据库；损坏的策略不能静默开启落盘。
fn read_policy(dir: &File) -> io::Result<String> {
    check_owner(dir)?;
    let flags = OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let pinned = File::from(openat(dir, Path::new(NAME), flags, Mode::empty())?);
    // 对描述符而非路径校验大小和权限，防止检查后改名替换。
    let meta = pinned.metadata()?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.len() > MAX_POLICY_BYTES
    {
        return Err(invalid());
    }
    // 通过已核验的 inode 读取，路径换名不能让读者跟随链接或阻塞设备。
    let mut text = String::new();
    let file = File::open(descriptor(&pinned))?;
    file.take(MAX_POLICY_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_POLICY_BYTES {
        return Err(invalid());
    }
    Ok(text)
}

pub(in crate::server) fn check_owner(dir: &File) -> io::Result<()> {
    // 目录必须属于当前用户，其他账户不能替换私有策略。
    let meta = dir.metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "日志存储策略无效")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_log_policy_retains_its_recovery_snapshot() -> io::Result<()> {
        // 恢复前后以原快照逐项比对；添加默认键也会改变已经记录的恢复内容。
        let legacy = json!({"formatVersion":1,"policy":{"enabled":false,"compress":true,"maxFileMiB":4,
            "maxFileAgeSeconds":90,"maxSessionMiB":12,"maxFiles":3,"maxTotalMiB":22,"maxDays":1}});
        let policy: StoragePolicy = serde_json::from_value(legacy["policy"].clone())?;
        assert_eq!(policy.recovery_value(), legacy);
        assert_eq!(policy.control_value()["rawGameCapture"], false);
        let enabled = StoragePolicy { raw_game_capture: true, ..policy };
        assert_eq!(enabled.recovery_value()["policy"]["rawGameCapture"], true);
        Ok(())
    }
}
