//! 通过真实发行树验证组件登记，替代物的字节相同也不能继承操作权。
use super::{Home, Result, move_fixture, row, write_fixture};
use anyhow::Context;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub(super) fn component_tree(path: &Path) -> Result {
    fs::create_dir_all(path)?;
    // 组件通过本地受管发布识别标记与可执行入口，非测试直接登记。
    let marker = "id='fixture'\nfamily='Fixture'\nversion='v1'\n";
    write_fixture(path.join(".ssmt4-proton.toml"), marker)?;
    let entry = path.join("proton");
    write_fixture(&entry, b"fixture")?;
    fs::set_permissions(entry, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

// 组件恢复用例共用真实发布路径，不直接向 SQLite 插入受管登记。
pub(super) fn publish_component(h: &Home) -> Result<PathBuf> {
    h.ok(&[], None)?;
    component_tree(&h.root().join("proton/fixture"))?;
    h.json(&["ui-proton", "local"])?;
    Ok(h.root().join("Proton/Fixture/v1"))
}

#[test]
fn installs_component_writer_leaves_tombstone_and_rejects_replacement() -> Result {
    let h = Home::new()?;
    let active = publish_component(&h)?;
    let key = "proton/fixture";
    let kind = "installed-component";
    let first = h.check()?;
    assert_eq!(row(&first, kind, key)["state"], "consistent");
    // 小写来源树与正式安装路径不同；只替换已发布的那棵树。
    let original = active.with_file_name(".original");
    move_fixture(&active, &original)?;
    // 用同一夹具生成逐字节相同的树，只改变磁盘对象的身份。
    component_tree(&active)?;
    let replaced = h.check()?;
    assert_eq!(row(&replaced, kind, key)["actions"], json!([]));
    // 将原树放回才能完成真实卸载；删除提交会留下上一代而非忘记该键。
    move_fixture(&active, active.with_file_name(".replacement"))?;
    move_fixture(original, &active)?;
    h.ok(&["ui-proton", "remove", "fixture"], None)?;
    assert!(!active.exists());
    // 磁盘消失之外还要看恢复头：明确删除保留上一代，和丢失不等价。
    let tombstone: (Option<String>, Option<String>) = h
        .index()?
        .query_row("SELECT current, previous FROM heads WHERE kind=?1 AND key=?2", [kind, key], |r| r.try_into())
        .context("回读组件删除后的可信代次")?;
    assert!(tombstone.0.is_none() && tombstone.1.is_some(), "{tombstone:?}");
    assert_eq!(row(&h.check()?, kind, key)["state"], "consistent");
    Ok(())
}
