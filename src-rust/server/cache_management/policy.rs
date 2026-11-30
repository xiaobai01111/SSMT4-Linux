//! 设置页与宿主读取同一个 global.conf。存储开关使用原子合并，只替换本页字段。
use crate::server::config::{Config, Scope, Settings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{io, str::FromStr, time::Duration};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Policy {
    // 全局配置允许扩展，缓存策略的 IPC 对象则只接受这四个字段。
    pub enabled: bool,
    #[serde(rename = "limitGiB")]
    // GiB 明确使用二进制单位，与页面输入和容量统计保持一致。
    pub limit_gib: u32,
    pub retention_days: u32,
    // 启动子项即使被保留也不能单独启用后台清理。
    pub on_startup: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self { enabled: false, limit_gib: 20, retention_days: 30, on_startup: false }
    }
}

fn field<T: FromStr>(fields: &Settings, key: &str, default: T) -> io::Result<T> {
    let Some(text) = fields.get(key) else {
        return Ok(default);
    };
    // 显式非法的策略不能静默缩短保留期，错误只影响缓存功能。
    let parsed = text.parse();
    parsed.map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("无效的缓存配置字段 {key}")))
}

impl Policy {
    pub(super) fn settings(active: &io::Result<Self>, saved: io::Result<Self>) -> Value {
        // 用户可以修复磁盘配置，即使本次启动读到的旧策略无效。
        let mut reply = json!({"saved":saved.as_ref().ok(),"active":active.as_ref().ok(),
            "activeIssue":active.as_ref().err().map(ToString::to_string)});
        if let Err(error) = saved {
            reply["savedIssue"] = json!(error.to_string());
            reply["defaults"] = json!(Policy::default());
        }
        reply
    }

    pub(super) fn limit(self) -> u64 {
        u64::from(self.limit_gib) << 30
    }

    pub(super) fn period(self) -> Duration {
        // 天数来自 u32；换算到 u64 秒可覆盖所有允许的输入。
        Duration::from_secs(u64::from(self.retention_days) * 86400)
    }

    // 读取活动目录里的 global.conf，不保留跨进程的可写配置副本。
    pub(super) fn load() -> io::Result<Self> {
        Self::from_fields(&Self::document()?)
    }

    pub(super) fn document() -> io::Result<Settings> {
        // 全局文件无法读取时应返回具体错误，不能给页面一份看似可保存的默认配置。
        Config::for_user()?.load(Scope::Global)
    }

    // 兼容创建在本功能之前的配置，读取缺项并不使用户选择发生变化。
    pub(super) fn from_fields(fields: &Settings) -> io::Result<Self> {
        let defaults = Self::default();
        Ok(Self {
            enabled: field(fields, "cacheAutoClean", defaults.enabled)?,
            limit_gib: field(fields, "cacheLimitGiB", defaults.limit_gib)?,
            retention_days: field(fields, "cacheRetentionDays", defaults.retention_days)?,
            on_startup: field(fields, "cacheCleanOnStartup", defaults.on_startup)?,
        })
    }

    pub(super) fn save(self) -> io::Result<Self> {
        // 持锁读取最新设置后再合并，其他页面的语言和存储配置不受影响。
        let saved = Config::for_user()?.save(Scope::Global, |fields| self.apply(fields))?;
        Self::from_fields(&saved)
    }

    fn apply(self, fields: &mut Settings) {
        for (key, value) in [
            ("cacheAutoClean", self.enabled.to_string()),
            ("cacheLimitGiB", self.limit_gib.to_string()),
            ("cacheRetentionDays", self.retention_days.to_string()),
            ("cacheCleanOnStartup", self.on_startup.to_string()),
        ] {
            fields.insert(key.into(), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_settings_survive_roundtrip_and_bad_values_are_rejected() -> io::Result<()> {
        let mut fields = Settings::from([("language".into(), "en".into())]);
        assert_eq!(Policy::from_fields(&fields)?, Policy::default());
        let saved = Policy { enabled: true, limit_gib: 0, retention_days: 180, on_startup: true };
        saved.apply(&mut fields);
        assert_eq!(Policy::from_fields(&fields)?, saved);
        assert_eq!(fields["language"], "en");
        // 负数不能通过配置文件或 IPC 转换为无符号天数。
        fields.insert("cacheRetentionDays".into(), "-1".into());
        assert!(Policy::from_fields(&fields).is_err());
        Ok(())
    }
    #[test]
    fn saved_policy_applies_only_to_the_next_host() -> io::Result<()> {
        use std::{env, process::Command};
        const MARKER: &str = "SSMT4_TEST_CACHE_POLICY_HOME";
        if let Some(home) = env::var_os(MARKER) {
            // 单独的进程持有唯一的测试 HOME，应用真实配置文件不进入测试范围。
            assert_eq!(env::var_os("HOME"), Some(home));
            return check_saved();
        }
        let home = tempfile::tempdir()?;
        // 不在并行测试进程中改写 HOME；子进程退出前临时目录保持有效。
        let result = Command::new(env::current_exe()?)
            .args(["--exact", "server::cache_management::policy::tests::saved_policy_applies_only_to_the_next_host"])
            .env(MARKER, home.path())
            .env("HOME", home.path())
            .output()?;
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
        Ok(())
    }

    fn check_saved() -> io::Result<()> {
        use super::super::Host;
        let host = Host::configured();
        Config::for_user()?.save(Scope::Global, |fields| {
            fields.insert("cacheRetentionDays".into(), "invalid".into());
        })?;
        let read = br#"{"op":"cachePolicy"}"#;
        let damaged = host.dispatch_if_supported(read).expect("支持读取")?;
        assert!(damaged["saved"].is_null() && damaged["savedIssue"].is_string());
        assert_eq!(damaged["defaults"]["retentionDays"], 30);
        let updated = Policy { retention_days: 7, enabled: true, ..Policy::default() };
        let request = serde_json::to_vec(&serde_json::json!({"op":"cacheSavePolicy","policy":updated}))?;
        let reply = host.dispatch_if_supported(&request).expect("支持保存")?;
        assert_eq!(reply["saved"]["retentionDays"], 7);
        // 保存回执分开给出活动与磁盘值，旧宿主继续按先前策略判断安全性。
        assert_eq!(reply["active"]["retentionDays"], 30);
        let next = Host::configured().dispatch_if_supported(br#"{"op":"cachePolicy"}"#).expect("支持读取")?;
        assert_eq!(next["saved"], next["active"]);
        assert_eq!(next["active"]["retentionDays"], 7);
        Ok(())
    }
}
