//! v3 改用 TOML，v2 的字段名与取值保持不变。v1 的全局 locale 和游戏 directory 分别改名，其余键保持原值。

use super::{INSTALL_DIR, LANGUAGE, Scope, Settings, VERSION, invalid};
use std::{collections::btree_map::Entry, io};

/// 新旧名称同时存在时只接受相等的值。冲突由用户决定，在磁盘上保留两项原始设置。
fn rename_key(fields: &mut Settings, old: &str, new: &str) -> io::Result<()> {
    let Some(value) = fields.remove(old) else {
        return Ok(());
    };
    match fields.entry(new.into()) {
        Entry::Vacant(entry) => {
            entry.insert(value);
            Ok(())
        }
        Entry::Occupied(entry) if entry.get() == &value => Ok(()),
        Entry::Occupied(_) => Err(invalid(format!("迁移冲突: {old} 与 {new} 的值不同"))),
    }
}

/// 在内存中取出版本号并升级字段，父模块验证整个结果后才将新版本写回。
/// v1 文件即使已使用新字段名，也要返回 true，让保存流程更新版本头。
pub(super) fn upgrade(scope: Scope<'_>, fields: &mut Settings) -> io::Result<bool> {
    let version = fields.remove("version");
    match version.as_deref() {
        // 读取现有 v2 文件不能触发写入。下次保存实际编辑时统一写为 TOML。
        Some(VERSION | "2") => Ok(false),
        Some("1") => {
            let (old, new) = match scope {
                Scope::Global => ("locale", LANGUAGE),
                Scope::Game(_) => ("directory", INSTALL_DIR),
            };
            rename_key(fields, old, new)?;
            Ok(true)
        }
        Some(other) => Err(invalid(format!("不支持的配置版本 {other:?}"))),
        None => Err(invalid("缺少 version 文件头")),
    }
}
