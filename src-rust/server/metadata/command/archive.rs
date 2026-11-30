//! 历史分页只读；用字符串传递 64 位游标，避免在 Chromium 中被舍入。
use super::super::{fixed::Store, history, invalid, objects, sql};
use super::required;
use serde_json::{Value, json};
use std::io;

const PAGE_SIZE: usize = 50;
// SQLite 结果仅用于定位已验证的对象，不把数据库列直接作为页面回执。
struct Entry {
    seq: i64,
    kind: String,
    key: String,
    digest: Option<String>,
}

impl Entry {
    fn from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let seq = row.get(0)?;
        let kind = row.get(1)?;
        let key = row.get(2)?;
        let digest = row.get(3)?;
        Ok(Self { seq, kind, key, digest })
    }

    fn display(&self, store: &Store) -> io::Result<Value> {
        let value = self.digest.as_deref().map(|d| objects::value(&store.objects, d)).transpose()?;
        // 归档对象本身不进入页面，只发送历史适配器筛出的展示字段。
        let mut view = history::display(&self.kind, &self.key, value.as_ref())?;
        view["cursor"] = json!(self.seq.to_string());
        Ok(view)
    }
}

pub(super) fn page(cursor: Option<&str>) -> io::Result<Value> {
    let cursor = cursor.map(str::parse::<i64>).transpose().map_err(|_| invalid("历史游标无效"))?.unwrap_or(i64::MAX);
    let store = required()?;
    // 严格小于前一页最后一条，翻页时不会重复显示同一归档项。
    let sql_text = "SELECT seq,kind,key,digest FROM archive WHERE seq<? ORDER BY seq DESC LIMIT ?";
    let mut query = store.db.prepare(sql_text).map_err(sql)?;
    let mut entries = query.query(rusqlite::params![cursor, PAGE_SIZE as i64 + 1]).map_err(sql)?;
    let mut rows = Vec::new();
    for _ in 0..PAGE_SIZE {
        let Some(row) = entries.next().map_err(sql)? else {
            break;
        };
        let entry = Entry::from_sql(row).map_err(sql)?;
        rows.push(entry.display(&store)?);
    }
    // 多读一条只判断下一页是否存在，不打开第 51 条的对象。
    let more = rows.len() == PAGE_SIZE && entries.next().map_err(sql)?.is_some();
    let next = rows.last().filter(|_| more).and_then(|row| row["cursor"].as_str());
    Ok(json!({"rows": rows, "nextCursor": next}))
}
