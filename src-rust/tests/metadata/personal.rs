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

pub(super) fn register_game(conn: &Connection, id: &str) -> Result {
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

#[test]
fn broken_game_backup_does_not_hide_or_change_an_independent_restore() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    let conn = Connection::open(db(&h))?;
    let kind = "game_launch_profiles";
    for id in ["damaged", "healthy"] {
        register_game(&conn, id)?;
        h.ok(&["ui-game-profile", "save", id], Some(&json!({"info":{"name":id}})))?;
    }
    // 两项同时丢失；只破坏其中一个恢复对象，不能按当前的空库确认任何删除。
    let deleted = conn.execute("DELETE FROM game_launch_profiles", []).context("模拟两个启动配置一起丢失")?;
    assert_eq!(deleted, 2);
    close_fixture(conn)?;
    let digest = h.current_digest(kind, "damaged")?.context("测试游戏没有可信代次")?;
    let object = h.metadata().join("objects").join(&digest);
    write_fixture(&object, b"broken")?;
    let report = h.check()?;
    let damaged = row(&report, kind, "damaged");
    assert_eq!(damaged["state"], "unavailable");
    assert!(damaged["reason"].as_str().is_some_and(|r| r.contains("摘要")));
    assert_eq!(damaged["actions"], json!([]));
    h.choose_item(&report, row(&report, kind, "healthy"), "restore")?;
    h.ok(&["ui-metadata", "apply"], None)?;
    let conn = Connection::open(db(&h))?;
    // 回读实际发布的数据，不用页面显示的一致标志代替 SQLite 结果。
    let restored: (i64, String) =
        conn.query_row("SELECT count(*),json_extract(profile,'$.info.name') FROM game_launch_profiles", [], |r| r.try_into())?;
    assert_eq!(restored, (1, "healthy".into()));
    assert_eq!(h.current_digest(kind, "damaged")?.as_deref(), Some(digest.as_str()));
    assert_eq!(read_fixture(object)?, b"broken");
    Ok(())
}

#[test]
fn intact_file_backup_restores_even_when_the_indexed_copy_is_unusable() -> Result {
    let h = Home::new()?;
    h.bind_roots()?;
    let games = h.root().join("config/games");
    fs::create_dir_all(&games).context("准备独立的游戏配置目录")?;
    let active = games.join("fixture.conf");
    let original = b"version=2\ngame_id=fixture\nquality=old\n";
    let alternative = b"version=2\ngame_id=fixture\nquality=high\n";
    write_fixture(&active, original)?;
    h.ok(&[], None)?;
    let digest = h.current_digest("config-game", "fixture")?.context("缺少配置恢复点")?;
    let orphan = h.metadata().join("objects").join(&digest);
    let bytes = read_fixture(&orphan)?;
    // 模拟仅一行对象登记丢失。文件名及摘要仍匹配，也不能擅自重新认领该对象。
    let broken = Connection::open(h.metadata().join("index.sqlite3")).context("打开要模拟局部损坏的恢复索引")?;
    broken.pragma_update(None, "foreign_keys", false).context("准备未登记对象夹具")?;
    // 原对象字节要一直留在原路径；验证恢复成功不能只看活动配置。
    let removed = broken.execute("DELETE FROM objects WHERE digest=?", [&digest]).context("删除单个对象的索引行")?;
    assert_eq!(removed, 1);
    close_fixture(broken)?;
    let outside = b"version=2\ngame_id=fixture\nquality=outside\n";
    write_fixture(&active, outside)?;
    write_fixture(games.join("fixture.bak"), alternative)?;
    let report = h.check()?;
    assert_eq!(row(&report, "config-game", "fixture")["actions"], json!([]));
    let items = report["items"].as_array().context("恢复报告缺少条目")?;
    let backup =
        items.iter().find(|r| r["source"] == "backup" && r["kind"] == "config-game" && r["key"] == "fixture").context("独立备份未展示")?;
    h.choose_item(&report, backup, "restore")?;
    h.ok(&["ui-metadata", "apply"], None)?;
    // 单游戏仅恢复已核验的公开字段，新文件使用 TOML，原备份不重写。
    assert_eq!(read_fixture(active)?, b"version = 3\ngame_id = \"fixture\"\nquality = \"high\"\n");
    assert_eq!(read_fixture(games.join("fixture.bak"))?, alternative);
    assert_eq!(read_fixture(orphan)?, bytes);
    let saved = fs::read_dir(&games).context("打开保全目录")?.collect::<std::io::Result<Vec<_>>>().context("枚举保全的配置")?;
    let prior = saved.iter().find(|e| e.file_name().as_encoded_bytes().starts_with(b".ssmt4-recovery-")).context("未保留现场配置")?;
    assert_eq!(read_fixture(prior.path().join("fixture.conf"))?, outside);
    // 实际切换了配置头，回读并非因为旧头无法解释而虚报一致。
    assert_eq!(row(&h.check()?, "config-game", "fixture")["state"], "consistent");
    Ok(())
}
