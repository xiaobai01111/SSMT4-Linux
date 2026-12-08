//! 固定索引可以在活动数据和配置根都无法打开时独立检查及恢复。

use super::{Item, Snapshot, plan::ReadOnly};
use crate::server::filesystem::locations;
use std::{io, path::Path};

const KIND: &str = "layout";
const KEY: &str = "active";

/// Bootstrap may consult an existing, authenticated recovery head, but never initialize or reconcile it.
pub(in crate::server) fn trusted_for_binding() -> io::Result<Option<serde_json::Value>> {
    let Some(store) = super::fixed::Store::existing_read_only()? else { return Ok(None) };
    super::objects::check_index(&store.db)?;
    super::receipts::head(&store.db, KIND, KEY)?.map(|digest| super::objects::document(&store, &digest)).transpose()
}

// 固定布局的读取不使用由它自己解析出的活动根，也不把尚未生效的迁移计划当成已保存偏好。
pub(super) fn capture(_: &Path, _: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    match locations::capture_active() {
        Ok(Some(value)) => snapshot.items.push(Item { kind: KIND.into(), key: KEY.into(), value }),
        Ok(None) => snapshot.layout_absent = true,
        Err(error) => {
            // 损坏原件只作为“仍是同一现场”的见证，绝不是可被接受为可信值的候选。
            if let Ok(witness) = locations::witness_active() {
                snapshot.witnesses.insert((KIND.into(), KEY.into()), witness);
            }
            snapshot.issues.push((KIND.into(), KEY.into(), error.to_string()));
        }
    }
    Ok(())
}

fn value(item: &Item) -> io::Result<&serde_json::Value> {
    if item.kind != KIND || item.key != KEY {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "未知的存储位置恢复项"));
    }
    Ok(&item.value)
}

// 报告时先核验卷身份；真正发布时控制层还须在独占租约内重新核验。
pub(super) fn preflight(_: &Path, _: &Path, item: &Item) -> io::Result<()> {
    locations::check_recovery(value(item)?).map(drop)
}

pub(super) fn preflight_write(_: &Path, _: &Path, item: &Item) -> io::Result<()> {
    let directory = locations::check_recovery(value(item)?)?.ok_or(io::ErrorKind::NotFound)?;
    ReadOnly::Target.check(&directory)
}

pub(super) fn restore(_: (&Path, &Path), item: &Item, witness: Option<&str>) -> io::Result<()> {
    locations::restore_active(value(item)?, witness, |error| ReadOnly::Target.classify(error))
}
