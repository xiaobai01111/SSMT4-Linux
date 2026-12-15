//! 最终回执只记录确认清单里的序号、固定类别和结果；不保存原始键、来源、路径或字段值。
use super::{scan, sql};
use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};
use std::io;

pub(super) enum Domain {
    Database,
    Browser,
}

// 毫秒时间直接交给页面，超出 JavaScript Date 范围则不能充当有效的结算时间。
pub(super) fn display_time(at: u64) -> io::Result<u64> {
    if at <= 8_640_000_000_000_000 { Ok(at) } else { Err(super::invalid("恢复结算时间无效")) }
}

impl Domain {
    // 每个域的旧时间与新明细互斥，不允许跨域清理。
    fn names(&self) -> (&'static str, &'static str) {
        match self {
            Self::Database => ("rebuiltAt", "databaseRebuildReceipt"),
            Self::Browser => ("browserProfileRebuiltAt", "browserProfileRebuildReceipt"),
        }
    }

    pub(super) fn settle(self, tx: &Transaction<'_>, at: u64, items: Option<Vec<Item>>) -> io::Result<()> {
        let (legacy, detailed) = self.names();
        // 先写入新格式，再在同一事务内移除旧格式，不能留下没有时间的回执。
        let (remove, result) = match items {
            Some(items) => (legacy, scan::save(tx, detailed, Receipt { at, items })),
            None => (detailed, scan::save(tx, legacy, at)),
        };
        result?;
        // 两个名字只能在本次索引事务提交后同时切换。
        let removed = tx.execute("DELETE FROM state WHERE name=?", [remove]);
        removed.map(drop).map_err(sql)
    }

    pub(super) fn display(self, db: &Connection, value: &mut serde_json::Value) -> io::Result<()> {
        let (legacy, detailed) = self.names();
        // 时间和明细来自同一个已结算对象；旧时间本身不能证明任何项目成功。
        if let Some(receipt) = scan::state::<Receipt>(db, detailed)? {
            self.validate(&receipt.items)?;
            value[legacy] = display_time(receipt.at)?.into();
            value[detailed] = serde_json::to_value(receipt.items)?;
        } else {
            value[legacy] = serde_json::to_value(scan::state::<u64>(db, legacy)?.map(display_time).transpose()?)?;
            value[detailed] = serde_json::Value::Null;
        }
        Ok(())
    }

    fn validate(&self, items: &[Item]) -> io::Result<()> {
        let browser = matches!(self, Self::Browser);
        // 编号必须遵循用户确认时的展示顺序，数据库与档案不得互换回执。
        let ordered = items.iter().enumerate().all(|(index, item)| {
            let from_browser =
                matches!(item.kind, Kind::Browser | Kind::BrowserBookmarks | Kind::BrowserDraft | Kind::BrowserModPreferences);
            item.number == index + 1 && from_browser == browser
        });
        if items.is_empty() || !ordered {
            return Err(super::invalid("重建回执的范围或顺序无效"));
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
// 回执需要拒绝未知字段，避免把不同版本的状态当成已核验结果展示。
#[serde(deny_unknown_fields)]
struct Receipt {
    at: u64,
    items: Vec<Item>,
}

#[derive(Deserialize, Serialize)]
// 序号取自确认清单，不使用发布时的遍历顺序。
#[serde(deny_unknown_fields)]
pub(super) struct Item {
    pub number: usize,
    pub kind: Kind,
    pub outcome: Outcome,
}

#[derive(Deserialize, Serialize)]
// 未选择、不可用与未通过回读是独立结果，读取时不能合并。
#[serde(rename_all = "camelCase")]
pub(super) enum Outcome {
    Verified,
    VerifiedPublicOnly,
    NotSelected,
    Unavailable,
    NeedsConfiguration,
    NotVerified,
}

// 保留旧业务类别的拼写；它们不是通用的 kebab-case。
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Kind {
    DatabaseSchema,
    DatabaseOther,
    #[serde(rename = "game_directory_imports")]
    GameDirectoryImports,
    #[serde(rename = "game_launch_profiles")]
    GameLaunchProfiles,
    InstalledComponent,
    InstalledGame,
    #[serde(rename = "migoto_global")]
    MigotoGlobal,
    #[serde(rename = "migoto_importer_options")]
    MigotoImporterOptions,
    #[serde(rename = "proton_imports")]
    ProtonImports,
    Browser,
    BrowserBookmarks,
    BrowserDraft,
    BrowserModPreferences,
}

impl Kind {
    pub(super) fn from((kind, key): (&str, &str)) -> io::Result<Self> {
        // 数据库只有结构与剩余范围两个类别，其他键不能折算成剩余范围。
        if kind == "database" {
            return Self::database(key);
        }
        // 只有公开类别名能进入回执；业务键不得成为展示值。
        KINDS.iter().find_map(|(name, category)| (*name == kind).then_some(*category)).ok_or_else(unknown_kind)
    }

    fn database(key: &str) -> io::Result<Self> {
        match key {
            "schema" => Ok(Self::DatabaseSchema),
            "*" => Ok(Self::DatabaseOther),
            _ => Err(unknown_kind()),
        }
    }
}

// 本表是落盘与展示之间的允许名单，不能把新的业务类型自动写入旧协议。
const KINDS: &[(&str, Kind)] = &[
    ("game_directory_imports", Kind::GameDirectoryImports),
    ("game_launch_profiles", Kind::GameLaunchProfiles),
    ("installed-component", Kind::InstalledComponent),
    ("installed-game", Kind::InstalledGame),
    ("migoto_global", Kind::MigotoGlobal),
    ("migoto_importer_options", Kind::MigotoImporterOptions),
    ("proton_imports", Kind::ProtonImports),
    ("browser", Kind::Browser),
    ("browser-bookmarks", Kind::BrowserBookmarks),
    ("browser-draft", Kind::BrowserDraft),
    ("browser-mod-preferences", Kind::BrowserModPreferences),
];

fn unknown_kind() -> io::Error {
    super::invalid("未知的重建回执类别")
}
