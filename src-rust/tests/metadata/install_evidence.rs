//! 在临时 HOME 用真实 inode、发布收据与 SQLite 原件验证恢复权限。
//! 不模拟目录身份：复制同一收据与正文仍须被认作另一代次。
use super::{
    Home, Result,
    business_db::{db, row},
    move_fixture, read_fixture, write_fixture,
};
use anyhow::Context;
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const JOB: i64 = 9_007_199_254_741_303;
const GAME: &str = "evidence";
const MD5: &str = "900150983cd24fb0d6963f7d28e17f72";

// 收据只保存游戏发行时的相对入口，不依赖测试 HOME 的绝对路径。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt<'a> {
    job_id: i64,
    game_id: &'a str,
    folder: &'a str,
    channel: &'a str,
    quality: &'a str,
    version: &'a str,
    entry: &'a str,
    plan_sha256: &'a str,
}

// 跟正式登记一样，同时绑定任务父目录与本体；两者之一变更即失去原身份。
fn body_tag(parent: &Path, body: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for path in [parent, body] {
        let stat = fs::metadata(path)?;
        let birth = stat.created()?.duration_since(UNIX_EPOCH)?;
        for field in [stat.dev(), stat.ino(), birth.as_secs(), u64::from(birth.subsec_nanos())] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
    }
    Ok(bytes)
}

struct GameEvidence {
    root: PathBuf,
    integrity: Vec<u8>,
}

// 仅引导库结构；不能在伪造发布证据前就初始化恢复基线。
fn game(h: &Home) -> Result<GameEvidence> {
    h.ok(&["storage-bootstrap"], None)?;
    let root = h.root().join("Game").join(JOB.to_string());
    let body = root.join("Body");
    let cache = root.join("cache");
    for directory in [&body, &root.join("Prefix"), &cache] {
        fs::create_dir_all(directory)?;
    }
    write_fixture(body.join("launcher.exe"), b"abc")?;
    // 夹具刻意混合内联计划和外置索引，恢复后仍按各自原介质读取。
    let plan = serde_json::to_vec(&json!({
        "gameId": GAME, "folder":"Body", "revision":"a".repeat(64),
        "channel":"", "quality":"", "version":"1", "entry":"launcher.exe",
        "install":{"kind":"files"}, "totalSize":3, "targetSha256":"b".repeat(64),
        "assets":[{"path":"launcher.exe", "size":3, "hash":{"md5":MD5},
                    "urls":["https://example.invalid/abc"]}]
    }))?;
    let plan_sha: String = Sha256::digest(&plan).iter().map(|b| format!("{b:02x}")).collect();
    let receipt = Receipt {
        job_id: JOB,
        game_id: GAME,
        folder: "Body",
        channel: "",
        quality: "",
        version: "1",
        entry: "launcher.exe",
        plan_sha256: &plan_sha,
    };
    // 收据和索引头使用同一冻结计划摘要；校验原件内的终止换行也受保护。
    write_fixture(root.join(".ssmt4-game.json"), serde_json::to_vec(&receipt)?)?;
    let mut index = serde_json::to_vec(&(JOB, GAME, &plan_sha))?;
    index.push(b'\n');
    serde_json::to_writer(&mut index, &json!(["launcher.exe", 3, {"md5":MD5}]))?;
    index.push(b'\n');
    write_fixture(cache.join("integrity.jsonl"), &index)?;
    let index_sha: String = Sha256::digest(&index).iter().map(|b| format!("{b:02x}")).collect();
    // 外置原件还绑定 cache 目录身份；相同路径上的新目录不足以恢复。
    let stat = fs::metadata(&cache)?;
    let cache_id = [stat.dev().to_le_bytes(), stat.ino().to_le_bytes()].concat();
    let mut conn = Connection::open(db(h)).context("打开游戏发布夹具业务库")?;
    let tx = conn.transaction().context("准备同事务登记游戏发布证据")?;
    let registration = tx.execute(
        "INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256,integrity_sha256,body_id)
        VALUES(?1,?2,'Body','','','1','launcher.exe',?3,?4,?5)",
        params![GAME, JOB, plan_sha, index_sha, body_tag(&root, &body)?],
    )?;
    let evidence = tx.execute(
        "INSERT INTO game_installed_metadata(job_id,plan_sha256,plan_bytes,integrity_sha256,integrity_path,cache_id)
        VALUES(?1,?2,?3,?4,'cache/integrity.jsonl',?5)",
        params![JOB, plan_sha, plan, index_sha, cache_id],
    )?;
    let settlement = tx.execute(
        "INSERT INTO install_history(job_id,kind,release_id,phase,display_name,total_bytes) VALUES(?1,'game',?2,'complete','Evidence',3)",
        params![JOB, GAME],
    )?;
    // 安装、原件与终态关联必须同时结算，缺一条就不是完整发布。
    assert_eq!((registration, evidence, settlement), (1, 1, 1));
    let committed = tx.commit();
    committed.context("提交游戏安装、证据与完成历史")?;
    drop(conn);
    // 第一次启动只读采集已经正式发布且结算的数据。
    h.ok(&[], None)?;
    Ok(GameEvidence { root, integrity: index })
}

fn includes(item: &Value, action: &str) -> bool {
    item["actions"].as_array().expect("已安装项报告应包含可选方向数组").iter().any(|value| value == action)
}

#[test]
fn installs_recover_exact_missing_index_and_only_verified_registration() -> Result {
    let h = Home::new()?;
    let GameEvidence { root, integrity } = game(&h)?;
    let key = format!("{GAME}/{JOB}");
    let kind = "installed-game";
    let index = root.join("cache/integrity.jsonl");
    assert_eq!(row(&h.check()?, kind, &key)["state"], "consistent");
    // 坏索引仍是现场原件，不允许覆盖；删除后才可在原父目录补回可信字节。
    write_fixture(&index, b"unexpected index")?;
    let bad = h.check()?;
    assert!(!includes(row(&bad, kind, &key), "restore"));
    let unexpected = read_fixture(&index)?;
    assert_eq!(unexpected, b"unexpected index");
    fs::remove_file(&index)?;
    let missing = h.check()?;
    let item = row(&missing, kind, &key);
    assert!(includes(item, "restore"), "{item}");
    assert!(!includes(item, "accept"));
    h.choose_item(&missing, item, "restore")?;
    h.ok(&["ui-metadata", "apply"], None)?;
    // 比较整份原件（含换行），不能只验证重新编码后的解析结果。
    let restored = read_fixture(&index)?;
    assert_eq!(restored, integrity);

    // 丢失登记后恢复独立证明，不能借结算触发器重造可见历史或任务。
    let live = Connection::open(db(&h)).context("打开游戏原登记库以模拟丢失")?;
    live.execute_batch(
        "PRAGMA foreign_keys=ON; DELETE FROM game_installations; DELETE FROM install_history;
        DELETE FROM game_installed_metadata;",
    )
    .context("移除现场游戏登记及其历史和原件记录")?;
    drop(live);
    let missing = h.check()?;
    h.choose_item(&missing, row(&missing, kind, &key), "restore")?;
    h.ok(&["ui-metadata", "apply"], None)?;
    let live = Connection::open(db(&h)).context("打开恢复后的游戏登记库")?;
    let association: (i64, i64, i64) = live.query_row(
        "SELECT (SELECT job_id FROM game_installation_proofs), (SELECT count(*) FROM install_history),
                (SELECT count(*) FROM download_tasks WHERE kind='game')",
        [],
        |r| r.try_into(),
    )?;
    assert_eq!(association, (JOB, 0, 0));
    drop(live);
    // 留着旧本体，防止文件系统重用其 inode；新目录正文和相对路径完全相同。
    move_fixture(root.join("Body"), root.join("original-body"))?;
    fs::create_dir(root.join("Body"))?;
    write_fixture(root.join("Body/launcher.exe"), b"abc")?;
    let replaced = h.check()?;
    // 替换发生在成功恢复之后：旧逻辑登记不会为新 inode 授予卸载权。
    assert_eq!(row(&replaced, kind, &key)["actions"], json!([]));
    Ok(())
}

fn component_tree(path: &Path) -> Result {
    fs::create_dir_all(path)?;
    let marker = "id='fixture'\nfamily='Fixture'\nversion='v1'\n";
    write_fixture(path.join(".ssmt4-proton.toml"), marker)?;
    let entry = path.join("proton");
    write_fixture(&entry, b"fixture")?;
    fs::set_permissions(entry, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn installs_component_writer_leaves_tombstone_and_rejects_replacement() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    let source = h.root().join("proton/fixture");
    // 通过真实本地导入业务写者发布，不给数据库直接造一个组件登记。
    component_tree(&source)?;
    h.json(&["ui-proton", "local"])?;
    let key = "proton/fixture";
    let kind = "installed-component";
    let first = h.check()?;
    assert_eq!(row(&first, kind, key)["state"], "consistent");
    // 小写来源树与正式安装路径不同；只替换已发布的那棵树。
    let active = h.root().join("Proton/Fixture/v1");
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
