//! 游戏包只能声明逐个备份的无凭据设置文件，不能登记存档、运行时代码或通配目录。
use super::invalid;
use crate::server::{
    game_install::manifest,
    metadata::configuration::{credential_key, credential_url},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, io, path::Path};

// 只保存小型设置文件；单个声明不能让常规扫描读取整棵媒体树。
pub(crate) const LIMIT: u64 = 1024 * 1024;

// 闭集表示安装内部的两种所有权，不允许任意宿主目录或自选 Wine 路径。
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RecoveryScope {
    Game,
    Prefix,
}

impl RecoveryScope {
    // 界面键与声明使用同一作用域名，归档不会拿窗口当前游戏推导目标。
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Prefix => "prefix",
        }
    }
}

// [[recovery_files]] 的 path 相对于指定的游戏本体或私有 Prefix。不能引用启动配置或用户存档。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecoveryFile {
    pub(crate) scope: RecoveryScope,
    // 保留发布者的相对拼写，避免在区分大小写的卷上改写到另一文件。
    pub(crate) path: String,
}

// 这是通用数据分类，不以游戏、发行商或推测的配置文件名授权读取。
fn path_part(part: &str) -> bool {
    let stem = part.rsplit_once('.').map_or(part, |(stem, _)| stem);
    !part.starts_with('.')
        && safe_key(stem)
        && !stem.split(['.', '_', '-']).any(|part| {
            matches!(
                part.to_ascii_lowercase().as_str(),
                "save" | "saves" | "savegame" | "savegames" | "savedgames" | "saved games" | "account" | "accounts" | "keyring" | "scripts"
            )
        })
}

impl RecoveryFile {
    fn extension(&self) -> Option<&str> {
        Path::new(&self.path).extension()?.to_str()
    }

    fn validate(&self) -> io::Result<()> {
        // 共用安装清单的 Windows 路径规则，不把反斜杠、盘符或设备别名当本地路径。
        manifest::validate_path(&self.path)?;
        // Wine 的顶层注册表和系统盘目录对同一前缀中的程序共享，不属于游戏设置。
        let in_private_drive = self
            .path
            .strip_prefix("drive_c/")
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(top, _)| !top.eq_ignore_ascii_case("windows"));
        if self.path.len() > 1024
            || !self.path.split('/').all(path_part)
            || !matches!(self.extension(), Some("ini" | "cfg" | "conf" | "toml" | "json"))
            || (self.scope == RecoveryScope::Prefix && !in_private_drive)
        {
            return Err(invalid("可恢复文件必须是受管游戏或私有 C: 中的普通设置文件"));
        }
        Ok(())
    }

    pub(super) fn validate_all(files: &[Self]) -> io::Result<()> {
        // 即使有多项合法文件，也要给一次盘点设置清晰的归档预算。
        if files.len() > 32 {
            return Err(invalid("单个游戏最多声明 32 个可恢复设置文件"));
        }
        let mut seen = BTreeSet::new();
        for file in files {
            file.validate()?;
            // 大小写和组合字符别名不能在同一作用域声明两份可独立写入的目标。
            let path = file.path.split('/').map(manifest::component_key).collect::<Vec<_>>().join("/");
            if !seen.insert((file.scope, path)) {
                return Err(invalid("可恢复设置文件路径重复"));
            }
        }
        Ok(())
    }

    // 结构仅用于拒绝敏感或可执行内容。入库和发布始终使用未重新编码的原字节。
    pub(crate) fn validate_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        // BOM 是格式标记，解析时剥离；调用方仍保存包含标记的字节序列。
        let text = std::str::from_utf8(bytes).map_err(invalid)?.trim_start_matches('\u{feff}');
        let ordinary = text.chars().all(|c| !c.is_control() || matches!(c, '\t' | '\r' | '\n'));
        if !ordinary || !self.valid_text(text) {
            return Err(invalid("设置不是受支持的无凭据文本，未归档或写入原件"));
        }
        Ok(())
    }

    fn valid_text(&self, text: &str) -> bool {
        // 明确支持的数据结构才交给对应解析器，扩展名不能让二进制变成可写设置。
        match self.extension() {
            Some("json") => serde_json::from_str::<Value>(text).is_ok_and(|v| v.is_object() && safe_value(&v)),
            Some("toml") => {
                toml::from_str::<toml::Table>(text).ok().and_then(|v| serde_json::to_value(v).ok()).is_some_and(|v| safe_value(&v))
            }
            _ => text.lines().all(ini_line),
        }
    }
}

fn safe_key(key: &str) -> bool {
    // 与现有凭据键检测互补：这里只禁止附带执行意义或会话身份的设置项。
    let name: String = key.bytes().filter(u8::is_ascii_alphanumeric).map(|c| char::from(c.to_ascii_lowercase())).collect();
    !credential_key(key)
        && !matches!(
            name.as_str(),
            "auth"
                | "session"
                | "sessionid"
                | "accesskey"
                | "username"
                | "login"
                | "command"
                | "exec"
                | "executable"
                | "script"
                | "prelaunch"
                | "postlaunch"
                | "autorun"
                | "startup"
        )
}

fn safe_text(text: &str) -> bool {
    // URL 内的认证信息可能不在结构化凭据键下，例如普通服务器地址。
    !text.contains("PRIVATE KEY") && !text.split_ascii_whitespace().any(|word| credential_url(word.trim_matches(['\'', '"'])))
}

fn safe_value(value: &Value) -> bool {
    // 不能只检查顶层：发行者常把显示、联网和账户分到不同对象。
    match value {
        Value::Object(fields) => fields.iter().all(|(key, v)| safe_key(key) && safe_value(v)),
        Value::Array(values) => values.iter().all(safe_value),
        Value::String(text) => safe_text(text),
        _ => true,
    }
}

fn ini_line(line: &str) -> bool {
    let line = line.trim();
    // 注释也会原样归档，不允许在注释中保留已识别的口令或登录 URL。
    if let Some(comment) = line.strip_prefix([';', '#']) {
        let comment = comment.trim();
        return !comment.starts_with('!') && safe_text(comment) && comment.split_once(['=', ':']).is_none_or(|(key, _)| safe_key(key));
    }
    if let Some(section) = line.strip_prefix('[').and_then(|name| name.strip_suffix(']')) {
        // 节名也可能标记一个账户区，不能只过滤赋值左侧。
        return safe_key(section);
    }
    line.is_empty() || line.split_once('=').is_some_and(|(key, value)| !key.trim().is_empty() && safe_key(key) && safe_text(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_settings_even_when_named_like_settings() {
        // 良性的文件名不能让脚本、可执行正文或已认证 URL 获得归档权。
        let file = RecoveryFile { scope: RecoveryScope::Game, path: "example.ini".into() };
        for bytes in [
            b"#!/bin/sh\nexit".as_slice(),
            b"MZ\0",
            b"api_token=abc",
            b"[display]\ncommand=evil",
            b"[display]\nurl=https://user:pass@host.invalid",
        ] {
            assert!(file.validate_bytes(bytes).is_err());
        }
        assert!(file.validate_bytes(b"\xef\xbb\xbf[display]\r\nquality = high\r\n").is_ok());
    }

    #[test]
    fn rejects_binary_script_credential_and_save_paths() {
        // 路径必须在解析字节前拒绝，否则读取本身就可能泄露私人数据。
        for (scope, path) in [
            (RecoveryScope::Game, "../elsewhere.ini"),
            (RecoveryScope::Game, "options/*.ini"),
            (RecoveryScope::Game, "game.exe"),
            (RecoveryScope::Game, "launch.sh"),
            (RecoveryScope::Game, "options/user.password.ini"),
            (RecoveryScope::Game, "save-games/snapshot.json"),
            (RecoveryScope::Prefix, "dosdevices/c:/game.ini"),
            (RecoveryScope::Prefix, "drive_c/windows/system.ini"),
            (RecoveryScope::Prefix, "drive_c/user.ini"),
        ] {
            let file = RecoveryFile { scope, path: path.into() };
            assert!(RecoveryFile::validate_all(&[file]).is_err(), "{path}");
        }
    }
}
