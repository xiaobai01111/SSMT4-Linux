//! 包配置与描述符同时损坏时，只有可信版已记录的包目录能把问题关联回游戏 ID。
use super::{Snapshot, fixed::Store, objects, sql};
use std::{collections::BTreeMap, io};
const KIND: &str = "local-game-package";

// 未带交付单的自定义包有效；只有同一稳定键的可信版本证明交付单后来丢失。
pub(super) fn descriptor_missing(kind: &str, current: Option<&serde_json::Value>, old: Option<&serde_json::Value>) -> Option<&'static str> {
    (kind == KIND
        && current.is_some_and(|value| value["descriptor"].is_null())
        && old.is_some_and(|value| value["descriptorSha256"].is_string()))
    .then_some("游戏包缺少交付描述符 manifests/package.json")
}

fn trusted_folders(store: &Store) -> io::Result<BTreeMap<String, Option<String>>> {
    // None 表示多个可信游戏共用一个目录名，不能据此推断归属。
    let mut stmt = store.db.prepare("SELECT key,current FROM heads WHERE kind=? AND current IS NOT NULL").map_err(sql)?;
    let rows = stmt
        .query_map([KIND], |r| {
            // 只从已登记的包取绑定，不采信损坏描述符中的 ID。
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(sql)?;
    let mut folders = BTreeMap::new();
    for row in rows {
        let (key, digest) = row.map_err(sql)?;
        // 缺少任一包的旧声明就无法证明目录名唯一。保留别名，损坏原因由该包自己的行报告。
        let Ok(item) = objects::document(store, &digest) else { return Ok(BTreeMap::new()) };
        let Some(folder) = item["folder"].as_str() else {
            continue;
        };
        folders.entry(format!("folder:{folder}")).and_modify(|v| *v = None).or_insert(Some(key));
    }
    Ok(folders)
}

pub(super) fn bind(store: &Store, s: &mut Snapshot) -> io::Result<()> {
    // 健康包已有稳定键。仅有受损别名时才打开可信包对象。
    if !s.issues.iter().any(|(kind, key, _)| kind == KIND && key.starts_with("folder:")) {
        return Ok(());
    }
    let folders = trusted_folders(store)?;
    for (kind, alias, _) in s.issues.iter_mut().filter(|(kind, _, _)| kind == KIND) {
        let resolved = folders.get(alias).and_then(Option::as_ref);
        let Some(key) = resolved else {
            continue;
        };
        // 损坏项及其现场见证必须使用同一键，才能拒绝报告生成后的同名换包。
        let witness = s.witnesses.remove(&(kind.clone(), alias.clone()));
        if let Some(witness) = witness {
            s.witnesses.insert((kind.clone(), key.clone()), witness);
        }
        alias.clone_from(key);
    }
    Ok(())
}
