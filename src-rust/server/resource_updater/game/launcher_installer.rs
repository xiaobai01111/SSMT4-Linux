//! 下载清单只授权一个可验证的 Windows 安装包，不进入启动回执。
use super::invalid;
use crate::server::game_install::{manifest, prefix_launcher::validate_exe};
use serde::Deserialize;
use std::io;

// 商店发布的引导器有固定体积上限，队列不依赖远端未核验的 Content-Length。
const PAYLOAD_LIMIT: u64 = 2 * 1024 * 1024 * 1024;

// 此类型只交给下载器；界面和运行助手使用独立的安装路径投影。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LauncherInstaller {
    pub(crate) url: String,
    pub(crate) filename: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

impl LauncherInstaller {
    pub(super) fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let installer: Self = serde_json::from_slice(bytes)?;
        // 安装包名称只标识一个本机文件，不能选择其他目录或 Windows 设备。
        if installer.filename.contains('/') || !manifest::hex(&installer.sha256, 64) || !(1..=PAYLOAD_LIMIT).contains(&installer.size) {
            return Err(invalid("前缀启动器安装包缺少安全文件名、大小或摘要"));
        }
        validate_exe(&installer.filename)?;
        // 沿用下载地址的无凭据约束，但安装包不接受测试下载器的明文回环例外。
        if installer.url.trim() != installer.url || manifest::source_url(&installer.url)?.scheme() != "https" {
            return Err(invalid("前缀启动器安装包地址必须为 HTTPS"));
        }
        Ok(installer)
    }
}

// 使用与交付包测试相同的有效清单，再逐一篡改字段。
#[cfg(test)]
pub(super) const INSTALLER_SPEC: &[u8] = br#"{"url":"https://example.test/setup?public=1","filename":"StudioInstaller.exe","size":7,
    "sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prefix_launcher_installer_rejects_unsafe_media_fields() -> io::Result<()> {
        let mut value: serde_json::Value = serde_json::from_slice(INSTALLER_SPEC)?;
        // 每次只换一个字段，确认不是夹具的其他内容触发拒绝。
        for (field, bad) in [
            ("url", json!("http://127.0.0.1/setup.exe")),
            ("url", json!("https:///example.test/setup.exe")),
            ("url", json!("https://user@example.test/setup.exe")),
            ("url", json!("https://example.test/setup.exe#skip")),
            ("filename", json!("../Setup.exe")),
            ("filename", json!("CON.exe")),
            ("filename", json!("Setup.sh")),
            ("size", json!(0)),
            ("size", json!(u64::MAX)),
            ("sha256", json!("A".repeat(64))),
        ] {
            let original = std::mem::replace(&mut value[field], bad);
            assert!(LauncherInstaller::from_bytes(&serde_json::to_vec(&value)?).is_err(), "{value}");
            value[field] = original;
        }
        Ok(())
    }
}
