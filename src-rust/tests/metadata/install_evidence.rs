//! 在临时 HOME 用真实 inode、发布收据与 SQLite 原件验证恢复权限。
//! 不模拟目录身份：复制同一收据与正文仍须被认作另一代次。
#[path = "component_renumber.rs"]
mod component_renumber;
#[path = "game_files.rs"]
mod game_files;

use super::{
    Home, Result,
    business_db::{db, row},
    legacy_object, move_fixture, read_fixture, write_fixture,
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
    let mut bytes = Vec::with_capacity(64);
    append_identity(parent, &mut bytes)?;
    append_identity(body, &mut bytes)?;
    Ok(bytes)
}

fn append_identity(path: &Path, bytes: &mut Vec<u8>) -> Result {
    // 出生时间使被删除后重用的 inode 不足以成为原目录证明。
    let stat = fs::metadata(path)?;
    let birth = stat.created()?.duration_since(UNIX_EPOCH)?;
    for field in [stat.dev(), stat.ino(), birth.as_secs(), u64::from(birth.subsec_nanos())] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    Ok(())
}

struct GameEvidence {
    root: PathBuf,
    integrity: Vec<u8>,
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn damage_object(h: &Home, digest: &str, bytes: &[u8]) -> Result<PathBuf> {
    // 必须破坏索引仍引用的原 inode，不靠另放一个未被引用的坏对象模拟。
    let object = h.metadata().join("objects").join(digest);
    write_fixture(&object, bytes)?;
    Ok(object)
}

// 仅引导库结构；不能在伪造发布证据前就初始化恢复基线。
fn game(h: &Home, associated: bool) -> Result<GameEvidence> {
    h.ok(&["storage-bootstrap"], None)?;
    let root = h.root().join("Game").join(JOB.to_string());
    let body = root.join("Body");
    let cache = root.join("cache");
    for directory in [&body, &root.join("Prefix"), &cache] {
        fs::create_dir_all(directory)?;
    }
    write_fixture(body.join("launcher.exe"), b"abc")?;
    let (entry, plan) = fixture_plan(&root, associated)?;
    let plan_sha = hash(&plan);
    let receipt =
        Receipt { job_id: JOB, game_id: GAME, folder: "Body", channel: "", quality: "", version: "1", entry, plan_sha256: &plan_sha };
    // 收据和索引头使用同一冻结计划摘要；校验原件内的终止换行也受保护。
    write_fixture(root.join(".ssmt4-game.json"), serde_json::to_vec(&receipt)?)?;
    let mut index = serde_json::to_vec(&(JOB, GAME, &plan_sha))?;
    index.push(b'\n');
    serde_json::to_writer(&mut index, &json!(["launcher.exe", 3, {"md5":MD5}]))?;
    index.push(b'\n');
    // 关联模式还须有精确匹配 C: 入口的单条 SHA-256 记录。
    if associated {
        serde_json::to_writer(&mut index, &json!([entry, 3, {"sha256":hash(b"abc")}]))?;
        index.push(b'\n');
    }
    write_fixture(cache.join("integrity.jsonl"), &index)?;
    let index_sha = hash(&index);
    // 外置原件还绑定 cache 目录身份；相同路径上的新目录不足以恢复。
    let stat = fs::metadata(&cache)?;
    let cache_id = [stat.dev().to_le_bytes(), stat.ino().to_le_bytes()].concat();
    let mut conn = Connection::open(db(h)).context("打开游戏发布夹具业务库")?;
    let tx = conn.transaction().context("准备同事务登记游戏发布证据")?;
    let registration = tx.execute(
        "INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256,integrity_sha256,body_id)
        VALUES(?1,?2,'Body','','','1',?3,?4,?5,?6)",
        params![GAME, JOB, entry, plan_sha, index_sha, body_tag(&root, &body)?],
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
    // 所有源证据在同一业务事务可见，再让真实宿主采集可信副本。
    if associated {
        fixture_association(h, &tx)?;
    }
    // 安装、原件与终态关联必须同时结算，缺一条就不是完整发布。
    assert_eq!((registration, evidence, settlement), (1, 1, 1));
    let committed = tx.commit();
    committed.context("提交游戏安装、证据与完成历史")?;
    drop(conn);
    // 第一次启动只读采集已经正式发布且结算的数据。
    h.ok(&[], None)?;
    Ok(GameEvidence { root, integrity: index })
}

fn fixture_plan(root: &Path, associated: bool) -> Result<(&'static str, Vec<u8>)> {
    // 关联只允许原 C: 启动器；同一夹具的独立游戏仍使用本体入口。
    let (entry, install) = if associated {
        let path = "Publisher/Launcher.exe";
        fs::create_dir_all(root.join("Prefix/drive_c/Publisher"))?;
        write_fixture(root.join("Prefix/drive_c").join(path), b"abc")?;
        (
            "C:/Publisher/Launcher.exe",
            json!({
                "kind":"installer", "setup":"launcher.exe", "entrySha256":hash(b"abc"), "prefixEntry":path
            }),
        )
    } else {
        ("launcher.exe", json!({"kind":"files"}))
    };
    // 夹具混合内联计划和外置索引，恢复后仍须按各自原介质读取。
    let plan = serde_json::to_vec(&json!({
        "gameId": GAME, "folder":"Body", "revision":"a".repeat(64),
        "channel":"", "quality":"", "version":"1", "entry":"launcher.exe",
        "install":install, "totalSize":3, "targetSha256":"b".repeat(64),
        "assets":[{"path":"launcher.exe", "size":3, "hash":{"md5":MD5},
                    "urls":["https://example.invalid/abc"]}]
    }))?;
    Ok((entry, plan))
}

fn fixture_association(h: &Home, db: &Connection) -> Result {
    // 外部正文与受管游戏树无关，仍使用同一任务号和原目录对象身份。
    let external = h.0.path().join("publisher-body");
    fs::create_dir(&external)?;
    let mut id = Vec::with_capacity(32);
    append_identity(&external, &mut id)?;
    let inserted = db.execute(
        "INSERT INTO game_directory_imports(game_id,job_id,folder,root,root_id,channel,entry) VALUES (?1,?2,'Body',?3,?4,'','')",
        params![GAME, JOB, external.to_str().context("外部测试目录不是 UTF-8")?, id],
    )?;
    assert_eq!(inserted, 1);
    Ok(())
}

fn includes(item: &Value, action: &str) -> bool {
    item["actions"].as_array().expect("已安装项报告应包含可选方向数组").iter().any(|value| value == action)
}

// 模拟业务库已有已核验的安装，只来得及在 Metadata 留下旧版的混合准备记录。
fn prepare_legacy_install(h: &Home, (kind, key): (&str, &str), history_key: &str) -> Result<(String, String)> {
    let installation = h.current_digest(kind, key)?.context("缺少真实安装登记恢复点")?;
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    let history = legacy_object(
        h,
        &index,
        &json!({
            "formatVersion":1,"jobId":history_key,"subjectKind":"game","status":"complete","hidden":false
        }),
    )?;
    // 只把头回退到写入前，绝不重造安装登记、物理收据或安装文件。
    let deleted = index.execute("DELETE FROM heads WHERE kind=?1 AND key=?2", (kind, key))?;
    let archived =
        index.execute("INSERT INTO heads(kind,key,current,generation) VALUES('download-history',?1,?2,1)", (history_key, &history))?;
    let grouped = index.execute(
        "INSERT INTO receipts(id,kind,key,after) VALUES('interrupted','download-history',?1,?2),('interrupted',?3,?4,?5)",
        params![history_key, history, kind, key, installation],
    )?;
    assert_eq!((deleted, archived, grouped), (1, 1, 2));
    Ok((installation, history))
}

#[test]
fn interrupted_legacy_install_recovers_registration_without_touching_its_history_member() -> Result {
    let h = Home::new()?;
    game(&h, false)?;
    let key = format!("{GAME}/{JOB}");
    let history_key = JOB.to_string();
    let kind = "installed-game";
    let (installation, history) = prepare_legacy_install(&h, (kind, &key), &history_key)?;
    // 退休成员的坏对象不能阻止仍有物理证据的原安装被确认为已结算。
    let old = damage_object(&h, &history, b"broken archive")?;
    h.ok(&[], None)?;
    assert_eq!(h.current_digest(kind, &key)?.as_deref(), Some(installation.as_str()));
    assert_eq!(h.current_digest("download-history", &history_key)?.as_deref(), Some(history.as_str()));
    let index = h.index()?;
    // 不能只证明关键头已经切换；只有已核验的关键成员应被消费。
    let pending: (String, String, i64) = index.query_row(
        "SELECT kind,after,(SELECT count(*) FROM receipts WHERE id='interrupted') FROM receipts WHERE id='interrupted'",
        [],
        |r| r.try_into(),
    )?;
    assert_eq!(pending, ("download-history".into(), history, 1));
    assert_eq!(read_fixture(old)?, b"broken archive");
    Ok(())
}

#[test]
fn installs_recover_exact_missing_index_and_only_verified_registration() -> Result {
    let h = Home::new()?;
    let GameEvidence { root, integrity } = game(&h, false)?;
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

#[test]
fn damaged_integrity_blob_disables_only_its_installation() -> Result {
    let h = Home::new()?;
    let GameEvidence { root, integrity } = game(&h, false)?;
    // 活动安装的原件仍在；损坏其备份的子件不能据此授权用户还原或重新认领。
    let object = damage_object(&h, &hash(&integrity), b"broken")?;
    let report = h.check()?;
    let item = row(&report, "installed-game", &format!("{GAME}/{JOB}"));
    assert_eq!(item["state"], "unavailable");
    assert_eq!(item["actions"], json!([]));
    // 损坏只影响使用该原件的项目，并且校验过程不改写现场与备份。
    assert_eq!(row(&report, "database", "schema")["state"], "consistent");
    assert_eq!(read_fixture(root.join("cache/integrity.jsonl"))?, integrity);
    assert_eq!(read_fixture(object)?, b"broken");
    Ok(())
}

#[test]
fn rebuild_requires_same_task_for_associated_import_without_requiring_components() -> Result {
    let h = Home::new()?;
    game(&h, true)?;
    component_tree(&h.root().join("proton/fixture"))?;
    h.json(&["ui-proton", "local"])?;
    move_fixture(h.root().join("Proton/Fixture/v1"), h.0.path().join("offline-component"))?;
    // 没有主库时必须重新验证原发布树，不能靠仍在恢复库的收据冒充安装。
    move_fixture(db(&h), h.0.path().join("original.sqlite3"))?;
    let report = h.check()?;
    let items = report["rebuild"]["items"].as_array().context("缺少重建预览")?;
    let item = |kind: &str| items.iter().find(|item| item["kind"] == kind).expect("缺少预览行");
    let install = item("installed-game");
    let import = item("game_directory_imports");
    let component = item("installed-component");
    let install_id = install["id"].as_str().context("原安装未通过核验")?;
    let import_id = import["id"].as_str().context("原关联未通过核验")?;
    assert_eq!(import["requires"], install_id);
    assert!(component["id"].is_null() && component["reason"].is_string());
    // 组件不可用不代表游戏登记无效；运行环境由正常启动链另行复核。
    // 关联可见不表示可单独恢复；两项一同选中才授权恢复关联。
    let payload = |items| json!({"reportId":report["reportId"],"items":items});
    let partial = h.run(&["ui-metadata", "rebuild"], Some(&payload(vec![import_id])))?;
    assert!(!partial.status.success());
    h.ok(&["ui-metadata", "rebuild"], Some(&payload(vec![import_id, install_id])))?;
    h.ok(&["ui-metadata", "apply"], None)?;
    let active = Connection::open(db(&h))?;
    // 关系回读比较两个真实任务号，同时确认没有登记不可用的组件。
    let observed: (i64, i64, i64) = active.query_row(
        "SELECT i.job_id,d.job_id,(SELECT count(*) FROM managed_installations) FROM game_installations i JOIN game_directory_imports d USING(game_id)",
        [], |r| r.try_into(),
    )?;
    assert_eq!(observed, (JOB, JOB, 0));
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

// 组件恢复用例共用真实发布路径，不直接向 SQLite 插入受管登记。
fn publish_component(h: &Home) -> Result<PathBuf> {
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
