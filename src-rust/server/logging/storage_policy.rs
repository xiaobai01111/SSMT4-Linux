//! 写者只在启动时读取持久策略；原始日志开关由每次新建的游戏会话读取。

use crate::server::{
    config::storage::replace,
    filesystem::{UserDirs, descriptor, locations},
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
const NAME: &str = "log-storage.json";
const MIB: u64 = 1024 * 1024;
const MAX_POLICY_BYTES: u64 = 4096;

// 表单读取的配额与写盘验证共用同一个值。既有策略的磁盘格式不含这些字段。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Limits {
    #[serde(rename = "maxFileMiB")]
    max_file_mib: u64,
    max_file_age_seconds: u64,
    #[serde(rename = "maxSessionMiB")]
    max_session_mib: u64,
    max_files: u64,
    #[serde(rename = "maxTotalMiB")]
    max_total_mib: u64,
    max_days: u64,
}

const LIMITS: Limits = Limits {
    max_file_mib: 64,
    max_file_age_seconds: 90 * 86_400,
    max_session_mib: 65_536,
    max_files: 1024,
    max_total_mib: 65_536,
    max_days: 365,
};
// 压缩依赖分卷，否则归档大小无法得到单卷上限的约束。
const MIN_COMPRESSED_FILE_MIB: u64 = 1;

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
    // 关闭时保留旧策略的磁盘格式。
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
        let valid = self.max_file_mib <= LIMITS.max_file_mib
            && self.max_file_age_seconds <= LIMITS.max_file_age_seconds
            && self.max_session_mib <= LIMITS.max_session_mib
            && self.max_files <= LIMITS.max_files
            && self.max_total_mib <= LIMITS.max_total_mib
            && self.max_days <= LIMITS.max_days
            && (!self.compress || self.max_file_mib >= MIN_COMPRESSED_FILE_MIB);
        valid.then_some(self).ok_or_else(invalid)
    }

    pub fn load() -> io::Result<Self> {
        let Some(dir) = locations::read_config_root()? else {
            return Ok(Self::default());
        };
        Ok(Self::read_at(&dir)?.unwrap_or_default())
    }

    pub fn save(self) -> io::Result<Self> {
        // 先校验参数再创建目录，拒绝请求不能改变用户存储。
        self.validate()?;
        let _layout = locations::writer_session()?;
        let dir = UserDirs::current()?.open_config_root()?;
        check_owner(&dir)?;
        // 与同一配置目录的写入串行；临时文件落盘后才替换旧策略。
        dir.lock()?;
        replace((&dir, NAME.as_ref()), &serde_json::to_string(&self)?)?;
        Ok(self)
    }

    pub(super) fn control_value(self) -> serde_json::Value {
        let mut value = serde_json::json!(self);
        // 界面总是收到明确的布尔值，旧磁盘快照则省略关闭值。
        value["rawGameCapture"] = self.raw_game_capture.into();
        value
    }

    // 只读界面按当前宿主版本提示输入范围；提交时仍必须重新校验。
    pub(super) fn form(self) -> serde_json::Value {
        serde_json::json!({
            "policy": self.control_value(),
            "limits": LIMITS,
            "minCompressedFileMiB": MIN_COMPRESSED_FILE_MIB,
        })
    }

    fn read_at(dir: &File) -> io::Result<Option<Self>> {
        let text = match read_policy(dir) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        // 即使文件来自旧版本或被手动编辑过，也必须满足当前写者的安全上限。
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

fn check_owner(dir: &File) -> io::Result<()> {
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
    fn legacy_log_policy_keeps_raw_capture_disabled_until_enabled() -> io::Result<()> {
        // 旧策略没有原始日志采集许可，读取兼容配置不能自行开启。
        let legacy = json!({"enabled":false,"compress":true,"maxFileMiB":4,
            "maxFileAgeSeconds":90,"maxSessionMiB":12,"maxFiles":3,"maxTotalMiB":22,"maxDays":1});
        let policy: StoragePolicy = serde_json::from_value(legacy)?;
        assert_eq!(policy.control_value()["rawGameCapture"], false);
        let enabled = StoragePolicy { raw_game_capture: true, ..policy };
        assert_eq!(enabled.control_value()["rawGameCapture"], true);
        Ok(())
    }
}
