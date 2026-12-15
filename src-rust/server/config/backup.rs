//! 每个配置文件旁只保留一份 .bak。备份保存源文件的原始字节，恢复时兼容旧格式。

use super::{Scope, Settings, apply_defaults, at_path, read_file, read_settings, render_document, storage};
use std::io;

/// 先确认源文件有效才更新备份槽；手工排版和旧版本原文也能完整保留。
pub(super) fn create_backup(scope: Scope<'_>, (parent, live): storage::Target<'_>) -> io::Result<()> {
    let original = read_file(live)?;
    read_settings(scope, &original)?;
    let backup = live.with_extension("bak");
    at_path(&backup, storage::replace((parent, &backup), &original))
}

/// 恢复只依赖备份，无需先成功载入当前配置。v2 与 v3 按原文恢复，v1 升级后才发布。
pub(super) fn restore_backup(scope: Scope<'_>, target: storage::Target<'_>) -> io::Result<Settings> {
    let backup = target.1.with_extension("bak");
    let mut text = at_path(&backup, read_file(&backup))?;
    let (mut fields, migrated) = at_path(&backup, read_settings(scope, &text))?;
    if migrated {
        text = render_document(scope, &fields)?;
    }
    storage::restore(target, &text)?;
    apply_defaults(scope, &mut fields);
    Ok(fields)
}
