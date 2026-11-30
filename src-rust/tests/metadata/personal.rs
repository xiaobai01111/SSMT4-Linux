//! 实际个人设置写者生成恢复点；外部编辑、凭据和未选对象分别处理。

use super::{
    Home, Result,
    business_db::{close_fixture, db, row},
    read_fixture, write_fixture,
};
use anyhow::Context;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};

fn current(h: &Home, kind: &str, key: &str) -> Result<Option<Value>> {
    // 查索引指向的已提交代次，不从现场或待提交内容推断恢复点。
    let digest = h.current_digest(kind, key)?;
    // 摘要存在时必须成功回读；对象不可读或损坏不能被误作删除代次。
    digest
        .map(|digest| -> Result<Value> {
            let bytes = read_fixture(h.metadata().join("objects").join(&digest))?;
            Ok(serde_json::from_slice(&bytes).with_context(|| format!("解析个人数据对象 {digest}"))?)
        })
        .transpose()
}

fn saved(h: &Home, kind: &str, key: &str) -> Result<Value> {
    Ok(current(h, kind, key)?.with_context(|| format!("保存后 {kind}/{key} 不应是删除代次"))?)
}

fn register_game(conn: &Connection, id: &str) -> Result {
    let inserted = conn.execute("INSERT INTO game_resources VALUES(?1,?1,?1,'1','','','','[]','','','')", [id])?;
    assert_eq!(inserted, 1);
    Ok(())
}

fn save_importer(h: &Home) -> Result {
    // 导入器须在活动来源中登记，不能用直接 SQL 写入代替保存入口。
    let resource = h.root().join("resource/3DMigoto");
    fs::create_dir_all(&resource)?;
    write_fixture(
        resource.join("sources.toml"),
        "version=2\n[[sources]]\n\
        id='sample-importer'\nname='Sample'\nrepo='fixture/importer'\ngame_id='sample'\n",
    )?;
    let settings = json!({
        "executable":"","packageDirectory":"","libraryDirectory":"","arguments":"--quiet",
        "method":"direct","priority":"normal","delay":750,"timeout":60,"injection":"direct",
        "forceRendering":false,"silentWarnings":true,"hunting":false,"exportShaders":false,
        "callLogging":false,"debugLogging":false
    });
    h.ok(&["ui-migoto", "save"], Some(&json!({"importer":"sample-importer","settings":settings})))?;
    // 不能只检查开关：导入器的每个字段也应进入此导入器自己的对象。
    assert_eq!(saved(h, "migoto_importer_options", "sample-importer")?["options"], settings);
    Ok(())
}

#[test]
fn saves_real_profile_migoto_and_proton_writes_and_keeps_deletion() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    // 模拟已有资源目录；游戏配置本身必须由真实保存命令写入。
    let connection = Connection::open(db(&h))?;
    register_game(&connection, "sample")?;
    close_fixture(connection)?;
    let profile = json!({"info":{"name":"personal"},"launch":{"migotoEnabled":false}});
    h.ok(&["ui-game-profile", "save", "sample"], Some(&profile))?;
    assert_eq!(saved(&h, "game_launch_profiles", "sample")?["profile"], profile);

    h.ok(&["ui-migoto", "save"], Some(&json!({"enabled":true})))?;
    // 单例设置必须覆盖播种默认值，并能经独立的真实读取入口看到。
    assert_eq!(saved(&h, "migoto_global", "1")?["enabled"], true);
    assert_eq!(h.json(&["ui-migoto", "read"])?["enabled"], true);
    save_importer(&h)?;

    // Proton 导入只验证并登记外部程序；夹具文件不可被移动或认领。
    let external = h.0.path().join("External-Proton");
    fs::create_dir(&external)?;
    let executable = external.join("proton");
    let mut launcher = fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&executable)?;
    launcher.write_all(b"#!/bin/false\n")?;
    launcher.set_permissions(fs::Permissions::from_mode(0o755))?;
    drop(launcher);
    let path = external.to_str().context("临时 Proton 路径无法传给命令行")?;
    h.json(&["ui-proton", "import", path])?;
    assert_eq!(saved(&h, "proton_imports", path)?["path"], path);
    h.json(&["ui-proton", "forget", path])?;
    // 忘记登记应记录删除，但不触碰外部 Proton 文件。
    assert!(current(&h, "proton_imports", path)?.is_none());
    assert!(executable.is_file());
    // 删除后的现场和可信头都已无值，不应再为该路径显示异常。
    let checked = h.check()?;
    let items = checked["items"].as_array().context("校验报告缺少条目数组")?;
    assert!(items.iter().all(|item| { item["kind"] != "proton_imports" || item["key"] != path || item["state"] == "consistent" }));
    Ok(())
}

#[test]
fn healthy_restore_merges_only_selected_rows_and_retains_private_credentials() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    let path = db(&h);
    let before = path.metadata()?;
    let db = Connection::open(&path)?;
    register_game(&db, "selected")?;
    register_game(&db, "unselected")?;
    let trusted = json!({"info":{"name":"trusted"},"launch":{"migotoEnabled":false}});
    h.ok(&["ui-game-profile", "save", "selected"], Some(&trusted))?;
    // 凭据只留在现场，非选中的另一条记录也不能被合并操作覆盖。
    let live = json!({"info":{"name":"outside edit"},"launch":{
        "migotoEnabled":false,"env":[{"key":"NEXUS_TOKEN","value":"credential-fixture-excluded"}]}});
    let changed = db.execute("UPDATE game_launch_profiles SET profile=?1 WHERE game_id='selected'", [live.to_string()])?;
    assert_eq!(changed, 1);
    let unselected = json!({"info":{"name":"also outside edit"}});
    let added = db.execute("INSERT INTO game_launch_profiles VALUES('unselected',?1)", [unselected.to_string()])?;
    assert_eq!(added, 1);
    close_fixture(db)?;

    let report = h.check()?;
    // 检查报告有字段角色、无凭据字节；只为选中的配置提交还原。
    assert!(report.to_string().contains("environment"));
    assert!(!report.to_string().contains("credential-fixture-excluded"));
    let selected = row(&report, "game_launch_profiles", "selected");
    assert_eq!(selected["state"], "changed");
    h.choose_item(&report, selected, "restore")?;
    h.ok(&["ui-metadata", "apply"], None)?;
    // 健康库应原位提交，而不是换一个丢失运行态的新主库。
    let after = path.metadata()?;
    assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
    let restored = h.json(&["ui-game-profile", "read", "selected"])?;
    assert_eq!(restored["info"], trusted["info"]);
    // 回读源库检查真实秘密仍在；报告与可信对象只保留普通字段。
    assert_eq!(restored["launch"]["env"], live["launch"]["env"]);
    assert_eq!(h.json(&["ui-game-profile", "read", "unselected"])?, unselected);
    assert_eq!(saved(&h, "game_launch_profiles", "selected")?["profile"], trusted);
    Ok(())
}
