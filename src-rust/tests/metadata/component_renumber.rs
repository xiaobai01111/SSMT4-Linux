//! 只替换临时 HOME 的设备编号和证据，用真实组件发布、校验与卸载验证边界。
use super::super::volume::{download_witness, foreign_witness, renumber, saved, write_numbered_marker};
use super::{Home, Result, component_tree, db, includes, legacy_object, move_fixture, publish_component, read_fixture, row, write_fixture};
use anyhow::Context;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, path::Path};

const KIND: &str = "installed-component";
const KEY: &str = "proton/fixture";

struct Alias {
    old: u64,
    original: String,
    older: String,
}

impl Alias {
    fn seed(h: &Home, index: &Connection) -> Result<Self> {
        let original = h.current_digest(KIND, KEY)?.context("组件没有原始可信头")?;
        let mut value: Value = serde_json::from_slice(&read_fixture(h.metadata().join("objects").join(&original))?)?;
        let current = value["tree"][0].as_u64().context("发布树缺少原设备号")?;
        let old = current ^ 1;
        // 两个原件都保持 inode 与创建时间，只有可信头保留改号前的记录。
        for field in ["tree", "marker"] {
            value[field][0] = json!(old);
        }
        let older = legacy_object(h, index, &value)?;
        set_head(index, (&older, &original))?;
        Ok(Self { old, original, older })
    }
}

fn set_head(index: &Connection, (current, previous): (&str, &str)) -> Result {
    index.execute("UPDATE heads SET current=?1,previous=?2 WHERE kind=?3 AND key=?4", [current, previous, KIND, KEY])?;
    Ok(())
}

// 不论拒绝还是同卷一致，报告都不能提供改写组件原件的动作。
fn expect_row(h: &Home, (field, expected): (&str, &str)) -> Result {
    let checked = h.check()?;
    let item = row(&checked, KIND, KEY);
    assert_eq!(item[field], expected, "{item}");
    assert_eq!(item["actions"], json!([]));
    Ok(())
}

fn consistent(h: &Home, head: &str) -> Result {
    expect_row(h, ("state", "consistent"))?;
    assert_eq!(h.current_digest(KIND, KEY)?.as_deref(), Some(head));
    Ok(())
}

fn register_alias(h: &Home, alias: &Alias) -> Result {
    let original_marker = saved(h)?;
    assert_eq!(renumber(h, &mut original_marker.clone())?, alias.old as i64);
    // 启动下载宿主之前，只凭已核验、同根同挂载的 v2 标记解释旧号。
    consistent(h, &alias.older)?;
    assert!(h.json(&["download-center-host"])?["socket"].is_string());
    write_numbered_marker(h, &original_marker)?;
    // 恢复固定标记后，只能从先前落盘的下载见证读取旧号。
    consistent(h, &alias.older)
}

fn reject_foreign_volume(h: &Home, index: &Connection, alias: &Alias) -> Result {
    let witness = download_witness(h)?;
    let saved = read_fixture(&witness)?;
    write_fixture(&witness, foreign_witness(&saved)?)?;
    // 已确认换卷时，即使设备号碰巧等于可信记录，也不授予操作权。
    set_head(index, (&alias.original, &alias.older))?;
    expect_row(h, ("reason", "dataRecovery.reason.componentVolume"))?;
    write_fixture(&witness, saved)?;
    set_head(index, (&alias.older, &alias.original))
}

// 恢复只回填主库的登记，不替换仍在原卷上的收据。
fn restore_registration(h: &Home, digest: &str, marker: &Path) -> Result {
    let bytes = read_fixture(marker)?;
    assert_eq!(Connection::open(db(h))?.execute("DELETE FROM managed_installations WHERE kind='proton' AND release_id='fixture'", [])?, 1);
    // 数据库登记消失不代表磁盘原件丢失，确认恢复只重建登记。
    let missing = h.check()?;
    let item = row(&missing, KIND, KEY);
    assert!(includes(item, "restore"), "{item}");
    h.choose_item(&missing, item, "restore")?;
    h.ok(&["ui-metadata", "apply"], None)?;
    consistent(h, digest)?;
    assert_eq!(read_fixture(marker)?, bytes);
    Ok(())
}

fn reject_replaced_files(h: &Home, active: &Path, marker: &Path) -> Result {
    let kept = marker.with_file_name(".original-marker");
    move_fixture(marker, &kept)?;
    fs::copy(&kept, marker)?;
    // 同字节新 inode 不等于同一收据；再测原 inode 内容已改变。
    expect_row(h, ("reason", "dataRecovery.reason.componentReceipt"))?;
    move_fixture(&kept, marker)?;
    let bytes = read_fixture(marker)?;
    let mut altered = bytes.clone();
    altered.extend_from_slice(b"\narch='replacement'\n");
    write_fixture(marker, altered)?;
    expect_row(h, ("reason", "dataRecovery.reason.componentReceipt"))?;
    write_fixture(marker, bytes)?;
    // 收据和值都相同也不够：还要验证整个发布目录是原对象。
    let original_tree = active.with_file_name(".original");
    move_fixture(active, &original_tree)?;
    component_tree(active)?;
    expect_row(h, ("reason", "dataRecovery.reason.componentDirectory"))?;
    move_fixture(active, active.with_file_name(".replacement"))?;
    move_fixture(original_tree, active)
}

#[test]
fn installs_component_renumbering_requires_original_tree_and_receipt() -> Result {
    let h = Home::new()?;
    let active = publish_component(&h)?;
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    let alias = Alias::seed(&h, &index)?;
    // 在任何旧编号见证出现之前，原件相同也不能把旧号认成本卷。
    expect_row(&h, ("reason", "dataRecovery.reason.componentVolume"))?;
    register_alias(&h, &alias)?;
    reject_foreign_volume(&h, &index, &alias)?;
    drop(index);
    let marker = active.join(".ssmt4-proton.toml");
    restore_registration(&h, &alias.older, &marker)?;
    reject_replaced_files(&h, &active, &marker)?;
    // 放回原件后，显式卸载仍能用保留旧号的可信世代完成删除。
    h.ok(&["ui-proton", "remove", "fixture"], None)?;
    assert!(!active.exists());
    let tombstone: (Option<String>, Option<String>) =
        h.index()?.query_row("SELECT current, previous FROM heads WHERE kind=?1 AND key=?2", [KIND, KEY], |r| r.try_into())?;
    assert_eq!(tombstone, (None, Some(alias.older)));
    Ok(())
}
