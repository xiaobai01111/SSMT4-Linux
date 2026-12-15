//! 登记按已保存配置，预览按草稿，启动按当前会话实际载入的配置。
//! 运行类型不写入目录登记，切换设置也不会更换游戏任务、前缀或正文。

use super::{Binding, ImportState, RuntimeMode, Spec, manifest, source};
use rusqlite::Connection;
use std::{fs::File, io};

impl Spec<'_> {
    // 登记与恢复共用路径检查。仅关联正文时允许省略入口，独立启动器仍要验证 Windows 路径。
    pub(super) fn validate_entry(&self) -> io::Result<()> {
        if self.associated.is_none() && self.launcher.is_none() {
            manifest::validate_import_path(self.entry)?;
        } else if !self.entry.is_empty() || self.launcher.is_some() {
            manifest::validate_import_entry(self.entry)?;
        }
        if let Some(launcher) = self.launcher {
            launcher.validate()?;
        }
        Ok(())
    }

    pub(super) fn mode(&self, db: &Connection) -> io::Result<RuntimeMode> {
        // 关联不负责启动。独立导入若冻结了官方启动器，须先保存 Proton 模式。
        if self.associated.is_some() {
            return Ok(RuntimeMode::Proton);
        }
        let mode = RuntimeMode::saved(db, self.game)?;
        if self.launcher.is_some() && mode != RuntimeMode::Proton {
            return Err(ImportState::RuntimeMismatch.error());
        }
        Ok(mode)
    }
}

impl Binding {
    pub(super) fn entry_state(&self, dir: &File, mode: Option<RuntimeMode>) -> ImportState {
        match mode {
            None => stored(dir, &self.entry),
            Some(RuntimeMode::Native) if self.launcher.is_some() => ImportState::RuntimeMismatch,
            Some(mode) => selected(dir, &self.entry, mode),
        }
    }
}

// 恢复预检不依赖可能损坏的配置库。无法作为 Windows 入口的文件至少需要执行权限，
// 这项磁盘证据不提供启动授权，运行时仍必须以实际模式重验。
pub(super) fn stored(dir: &File, path: &str) -> ImportState {
    let executable = !path.is_empty() && manifest::validate_import_entry(path).is_err();
    source::entry_state(dir, path, executable)
}

pub(super) fn selected(dir: &File, path: &str, mode: RuntimeMode) -> ImportState {
    let executable = match mode {
        RuntimeMode::Native => true,
        RuntimeMode::Proton if path.is_empty() || manifest::validate_import_entry(path).is_ok() => false,
        _ => return ImportState::RuntimeMismatch,
    };
    source::entry_state(dir, path, executable)
}
