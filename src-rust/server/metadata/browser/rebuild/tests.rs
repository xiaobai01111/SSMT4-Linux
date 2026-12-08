//! 只用临时根和内存索引核对来源、删除凭据和可信版本。
use super::inventory::SOURCE_BLOCKED;
use super::*;
use crate::server::metadata::{
    browser::{
        identity::{BOOKMARKS, FILE_ORIGIN},
        observation,
    },
    witness::ObjectDirectory,
};
use rusqlite::params;
use serde_json::json;

#[test]
fn inventory_pins_registered_origins_and_tombstones_without_showing_backup_values() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = Root::open_owned(temp.path().to_owned())?;
    let dir = crate::server::metadata::witness::ObjectDirectory::temporary(temp.path())?;
    let db = Connection::open_in_memory().map_err(sql)?;
    db.execute_batch(include_str!("../../index.sql")).map_err(sql)?;
    let address = "http://127.0.0.1:4173";
    let file = Origin::new(FILE_ORIGIN)?;
    let loopback = Origin::new(address)?;
    // 相同角色分属两个来源；静态来源有数据，回环来源已有删除凭据。
    observation::save_origins(&db, BTreeSet::from([FILE_ORIGIN.into(), address.into()]))?;
    let payload = json!({"formatVersion":1,"links":[{"id":1,"name":"not in IPC","url":"https://example.invalid/"}]});
    let digest = objects::store_document(&db, &dir, &payload)?;
    let insert = "INSERT INTO heads(kind,key,current,generation) VALUES(?,?,?,1)";
    let inserted = db.execute(insert, params![BOOKMARKS, file.digest, digest]);
    inserted.map_err(sql)?;
    let tombstone = db.execute(insert, params![BOOKMARKS, loopback.digest, Option::<String>::None]);
    tombstone.map_err(sql)?;
    // 同一来源的角色从原先的规范键解析，不从恢复值中推测。
    let read = || Inventory::from_manifest(&Manifest::load(&db)?, (&root, "1:3"), (&dir, None));
    let before = read()?;
    // 验证展示不会携带摘要、目录代次或书签内容；正文只保留在本地执行库存。
    let selected = before.preview.items[0].id.clone().ok_or_else(|| invalid("完整书签必须可选"))?;
    assert_eq!(
        serde_json::to_value(&before.preview)?,
        json!({"items":[{"id":selected,"origin":FILE_ORIGIN,"kind":BOOKMARKS}],"blocker":null})
    );
    // 即使公开预览完全不变，删除代次或来源目录的变化也会废弃旧确认。
    db.execute("UPDATE heads SET generation=2 WHERE key=?", [&loopback.digest]).map_err(sql)?;
    let changed = read()?;
    assert_ne!(changed.preview.fingerprint, before.preview.fingerprint);
    // 有空前态的来源仍参与读回，但不能从删除记录构造出写入值。
    let (targets, _, _) = before.select(&[selected]);
    assert_eq!(targets[FILE_ORIGIN]["bookmarks"], payload);
    assert!(targets[address].is_empty());
    observation::save_origins(&db, BTreeSet::from([address.into()]))?;
    // 删除规范来源后仍须可见不可选原因，但其原地址不能由摘要还原。
    let unmatched = read()?;
    assert_eq!(serde_json::to_value(&unmatched.preview.items[0])?, json!({"origin":null,"kind":BOOKMARKS,"reason":SOURCE_BLOCKED}));
    Ok(())
}

#[test]
fn registered_object_and_root_binding_survive_device_renumbering() -> io::Result<()> {
    use crate::server::filesystem::volume;
    use std::{
        fs::{self, File},
        os::unix::fs::MetadataExt,
    };

    let temp = tempfile::tempdir()?;
    let root = Root::open_owned(temp.path().to_owned())?;
    let db = Connection::open_in_memory().map_err(sql)?;
    db.execute_batch(include_str!("../../index.sql")).map_err(sql)?;
    let file = Origin::new(FILE_ORIGIN)?;
    observation::save_origins(&db, BTreeSet::from([FILE_ORIGIN.into()]))?;

    fs::create_dir(temp.path().join(PROFILE_DIR))?;
    let profile = Profile::locate(temp.path())?;
    let stat = root.directory.metadata()?;
    let prior_dev = stat.dev().wrapping_add(1);
    let dir = File::open(temp.path())?;
    let objects = ObjectDirectory::bind(dir, stat.dev(), prior_dev)?;
    // 找不到实时设备号的旧键时，只从已认证同卷的登记号找回绑定。
    let legacy = format!("browser-profile-{prior_dev}:{}", stat.ino());
    let profile_inode = fs::metadata(&profile.path)?.ino();
    save(&db, &legacy, format!("{prior_dev}:{profile_inode}"))?;
    assert_eq!(root.binding(&db, &objects)?.as_deref(), Some(profile.identity.as_str()));
    save(&db, &root.key, &profile.identity)?;
    save(&db, &legacy, format!("{prior_dev}:1"))?;
    assert_eq!(root.binding(&db, &objects)?.as_deref(), Some(profile.identity.as_str()));
    assert!(profile.identity.starts_with(&volume::identify(&root.directory)?));
    let payload = json!({"formatVersion":1,"links":[]});
    let digest = objects::store_document(&db, &objects, &payload)?;
    let inserted = db.execute("INSERT INTO heads(kind,key,current,generation) VALUES(?,?,?,1)", params![BOOKMARKS, file.digest, digest]);
    inserted.map_err(sql)?;
    let inventory = Inventory::from_manifest(&Manifest::load(&db)?, (&root, &profile.identity), (&objects, None))?;
    // 已登记设备号和实时设备号不同，完整对象仍应进入最终选择。
    let selected = inventory.preview.items[0].id.clone().ok_or_else(|| invalid("重新编号不应隐藏同卷对象"))?;
    let (targets, _, _) = inventory.select(&[selected]);
    assert_eq!(targets[FILE_ORIGIN]["bookmarks"], payload);
    Ok(())
}
