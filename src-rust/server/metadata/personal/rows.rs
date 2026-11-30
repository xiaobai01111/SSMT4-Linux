//! 四类个人记录只按稳定业务键读写，不能解释外部库提供的列名或 SQL。

use super::{invalid, projection};
use crate::server::game_install::manifest::valid_id;
use rusqlite::{Connection, OptionalExtension, Row as SqlRow, params};
use serde_json::Value;
use std::{borrow::Cow, io, path::Path};

pub(super) const GLOBAL_KEY: &str = "1";

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Proton,
    Profile,
    Global,
    Importer,
}

// 同一个稳定种类对应一份独立恢复字段和一组当前库语句，两种格式不互相推断。
struct Definition {
    table: &'static str,
    archive_field: &'static str,
    list: &'static str,
    one: &'static str,
    upsert: &'static str,
    delete: Option<&'static str>,
}

impl Kind {
    pub(super) const ALL: [Self; 4] = [Self::Proton, Self::Profile, Self::Global, Self::Importer];

    pub(super) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    pub(super) fn name(self) -> &'static str {
        self.definition().table
    }

    pub(super) fn archive_field(self) -> &'static str {
        self.definition().archive_field
    }

    fn definition(self) -> &'static Definition {
        match self {
            Self::Proton => &Definition {
                table: "proton_imports",
                archive_field: "path",
                list: "SELECT path,path FROM proton_imports ORDER BY path",
                one: "SELECT path FROM proton_imports WHERE path=?1",
                upsert: "INSERT INTO proton_imports(path) VALUES(?1) ON CONFLICT(path) DO NOTHING",
                delete: Some("DELETE FROM proton_imports WHERE path=?1"),
            },
            Self::Profile => &Definition {
                table: "game_launch_profiles",
                archive_field: "profile",
                list: "SELECT game_id,profile FROM game_launch_profiles ORDER BY game_id",
                one: "SELECT profile FROM game_launch_profiles WHERE game_id=?1",
                upsert: "INSERT INTO game_launch_profiles(game_id,profile) VALUES(?1,?2) ON CONFLICT(game_id) DO UPDATE SET profile=excluded.profile",
                delete: Some("DELETE FROM game_launch_profiles WHERE game_id=?1"),
            },
            Self::Global => &Definition {
                table: "migoto_global",
                archive_field: "enabled",
                list: "SELECT CAST(id AS TEXT),CAST(enabled AS TEXT) FROM migoto_global ORDER BY id",
                one: "SELECT CAST(enabled AS TEXT) FROM migoto_global WHERE id=?1",
                // 全局单例覆盖嵌入迁移已写入的默认值；显式 false 不等于删除。
                upsert: "INSERT INTO migoto_global(id,enabled) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET enabled=excluded.enabled",
                delete: None,
            },
            Self::Importer => &Definition {
                table: "migoto_importer_options",
                archive_field: "options",
                list: "SELECT importer_id,options FROM migoto_importer_options ORDER BY importer_id",
                one: "SELECT options FROM migoto_importer_options WHERE importer_id=?1",
                upsert: "INSERT INTO migoto_importer_options(importer_id,options) VALUES(?1,?2) ON CONFLICT(importer_id) DO UPDATE SET options=excluded.options",
                delete: Some("DELETE FROM migoto_importer_options WHERE importer_id=?1"),
            },
        }
    }

    pub(super) fn row(self, key: &str) -> io::Result<Row<'_>> {
        // 登记外部路径不等于获得访问、复制或删除其中任何文件的权限。
        let valid = match self {
            Self::Proton => Path::new(key).is_absolute() && !key.contains('\0'),
            Self::Global => key == GLOBAL_KEY,
            Self::Profile | Self::Importer => valid_id(key),
        };
        valid.then_some(Row { kind: self, key }).ok_or_else(invalid)
    }

    pub(super) fn each_row(self, db: &Connection, mut visit: impl FnMut(String, io::Result<&str>) -> io::Result<()>) -> io::Result<()> {
        // 只有离线检查按键顺序遍历，在线写者只回读涉及的记录。
        let mut select = db.prepare(self.definition().list).map_err(io::Error::other)?;
        let mut rows = select.query([]).map_err(io::Error::other)?;
        while let Some(row) = rows.next().map_err(io::Error::other)? {
            // 读不到键时不能安全地归属故障，必须让调用方报告整表读取失败。
            let key: String = row.get(0).map_err(io::Error::other)?;
            // 坏键不读载荷；检查调用者仍收到原来的稳定键用于诊断。
            let value = self.row(&key).and_then(|_| text_column(row, 1).map_err(io::Error::other));
            visit(key, value)?;
        }
        Ok(())
    }
}

// 整表扫描和单键回读都只解释普通 TEXT；错误不会把原始值写进诊断。
fn text_column<'a>(row: &'a SqlRow<'_>, column: usize) -> rusqlite::Result<&'a str> {
    let stored = row.get_ref(column)?;
    stored.as_str().map_err(rusqlite::Error::from)
}

pub(super) fn enabled(text: &str) -> io::Result<bool> {
    // 从 SQLite 读到的是文本投影，不能把布尔值之外的整数误解释为 false。
    match text {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(invalid()),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Row<'a> {
    kind: Kind,
    key: &'a str,
}

// 从原库迁出的文本可直接借用；从独立载荷译回的文本则由调用者持有。
pub(super) enum Saved<'a> {
    Registration,
    Enabled(bool),
    Settings(Cow<'a, str>),
}

impl Row<'_> {
    pub(super) fn kind(self) -> Kind {
        self.kind
    }
    pub(super) fn key(&self) -> &str {
        self.key
    }

    fn fetch<T>(self, db: &Connection, decode: impl FnOnce(&SqlRow<'_>) -> rusqlite::Result<T>) -> io::Result<Option<T>> {
        // 仅无匹配行时返回 None；列类型不匹配等读取异常仍向上传递。
        let selected = db.query_row(self.kind.definition().one, [self.key], decode);
        selected.optional().map_err(io::Error::other)
    }

    pub(super) fn with_text<T>(self, db: &Connection, decode: impl FnOnce(&str) -> T) -> io::Result<Option<T>> {
        // 恢复读取现场凭据时仍要求普通 TEXT，且不复制整段 JSON 原文。
        let decoded = self.fetch(db, |row| text_column(row, 0).map(decode))?;
        Ok(decoded)
    }

    pub(super) fn projected(self, db: &Connection) -> io::Result<Option<Value>> {
        // 在 SQLite 行借用内解析，不复制可能含大幅图像的配置文本。
        let value = self.fetch(db, |row| {
            let bytes = row.get_ref(0)?.as_bytes()?;
            Ok(self.project_bytes(bytes))
        })?;
        value.transpose()
    }

    fn project_bytes(self, bytes: &[u8]) -> io::Result<Value> {
        // 读错只返回字段角色；任何未经验证的正文都不能出现在诊断里。
        let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
        let (public, _) = projection::project(self.kind, self.key, text)?;
        Ok(public)
    }

    pub(super) fn write_current(self, db: &Connection, value: Saved<'_>) -> io::Result<()> {
        let sql = self.kind.definition().upsert;
        // 两种还原路径都使用当前结构，只允许键与恢复值类型成对绑定。
        let written = match (self.kind, value) {
            (Kind::Proton, Saved::Registration) => db.execute(sql, [self.key]),
            (Kind::Global, Saved::Enabled(value)) => db.execute(sql, [value]),
            (Kind::Profile | Kind::Importer, Saved::Settings(text)) => db.execute(sql, params![self.key, text.as_ref()]),
            _ => return Err(invalid()),
        };
        let affected = written.map_err(io::Error::other)?;
        debug_assert!(affected <= 1, "唯一键只会写入一项");
        Ok(())
    }

    pub(super) fn delete_row(self, db: &Connection) -> io::Result<()> {
        let sql = self.kind.definition().delete.ok_or_else(invalid)?;
        // 删除用同一稳定键；未匹配任何行也是有效的已删除状态。
        let affected = db.execute(sql, [self.key]).map_err(io::Error::other)?;
        debug_assert!(affected <= 1, "唯一键只会删除一项");
        Ok(())
    }
}
