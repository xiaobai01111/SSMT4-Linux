//! 通过真实 CLI 核对跨启动的卷绑定；只改临时 HOME 的模拟旧编号，不挂载用户磁盘。
use super::{
    Connection, Context, Home, Result, Value,
    business_db::{db, row},
    fs, json, move_fixture,
    personal::register_game,
    read_fixture, write_fixture,
};
use std::{os::unix::fs::MetadataExt, path::PathBuf};

const KIND: &str = "game_launch_profiles";
const GAME: &str = "volume";

fn save_profile(h: &Home, name: &str) -> Result {
    h.ok(&["ui-game-profile", "save", GAME], Some(&json!({"info":{"name":name}})))?;
    Ok(())
}

fn marker(h: &Home) -> PathBuf {
    h.root().join("locations/metadata-v1")
}

pub(super) fn saved(h: &Home) -> Result<Value> {
    Ok(serde_json::from_slice(&read_fixture(marker(h))?)?)
}

// 先由真实宿主签发当前卷的标记，再制造旧记录；初始化失败不能算拒绝替换成功。
fn initialized() -> Result<(Home, Value)> {
    let home = Home::new()?;
    home.ok(&[], None)?;
    let db = Connection::open(db(&home)).context("打开用于登记卷测试游戏的业务库")?;
    register_game(&db, GAME)?;
    // 测试使用真实保存入口生成可验证的游戏对象，不能用默认空档案充当旧世代。
    save_profile(&home, "original")?;
    let mark = saved(&home)?;
    Ok((home, mark))
}

fn set_marker(h: &Home, value: &Value) -> Result {
    write_fixture(marker(h), &serde_json::to_vec(value)?)
}

fn legacy(mark: &mut Value) -> Result<String> {
    // 返回取下的原卷字段，作为旧格式以外的独立见证。
    let volume = mark.as_object_mut().context("恢复库标记须为对象")?.remove("volume").context("新标记缺少卷身份")?;
    mark["version"] = json!(1);
    Ok(volume.as_str().context("卷身份须为字符串")?.to_owned())
}

// 从另一轮枚举留下的标记和对象登记必须一致；不能只改目录数字来模拟完整旧库。
pub(super) fn renumber(h: &Home, mark: &mut Value) -> Result<i64> {
    let old = (h.metadata().metadata().context("读取恢复目录的原设备号")?.dev() ^ 1) as i64;
    mark["directory"][0] = json!(old);
    mark["index"][0] = json!(old);
    write_numbered_marker(h, mark)?;
    Ok(old)
}

// 恢复原编号也要一起还原已登记对象的设备号，否则只修正标记不能读回对象。
pub(super) fn write_numbered_marker(h: &Home, mark: &Value) -> Result {
    let device = mark["directory"][0].as_i64().context("固定库缺少设备号")?;
    let db = Connection::open(h.metadata().join("index.sqlite3")).context("打开要模拟设备重排的索引")?;
    let changed = db.execute("UPDATE objects SET dev=?", [device]).context("模拟对象登记的设备号")?;
    assert!(changed > 0);
    set_marker(h, mark)
}

#[test]
fn stable_volume_keeps_heads_and_new_objects_after_device_renumbering() -> Result {
    let (h, mut mark) = initialized()?;
    let generation = row(&h.check()?, KIND, GAME)["generation"].as_i64().context("配置代次")?;
    let old = renumber(&h, &mut mark)?;
    assert_eq!(row(&h.check()?, KIND, GAME)["generation"], generation);
    // 保存新值后仍按原有卷内编号登记；下一进程能读到同一个新代次。
    save_profile(&h, "renumbered")?;
    assert_eq!(row(&h.check()?, KIND, GAME)["generation"], generation + 1);
    // 不能只看保存成功：错误使用实时编号会让后续进程拒绝刚写入的新对象。
    let foreign: i64 = h.index()?.query_row("SELECT COUNT(*) FROM objects WHERE dev!=?", [old], |r| r.get(0))?;
    assert_eq!(foreign, 0);
    Ok(())
}

#[test]
fn foreign_volume_and_byte_identical_replacements_are_not_adopted() -> Result {
    let (h, mark) = initialized()?;
    let mut foreign = mark.clone();
    foreign["volume"] = json!("ext:00000000-0000-4000-8000-000000000001");
    set_marker(&h, &foreign)?;
    // 只有无操作权限的降级回执才代表没有接管陌生库。
    let unavailable = |kind: &str, key: &str| -> Result {
        let r = h.check()?;
        let item = row(&r, kind, key);
        assert_eq!(item["state"], "unavailable");
        assert_eq!(item["actions"], json!([]));
        Ok(())
    };
    unavailable("metadata", "index")?;
    set_marker(&h, &mark)?;
    let digest = h.current_digest(KIND, GAME)?.context("游戏配置对象")?;
    // 留住原 inode，再将一字不差的副本放在同名位置；拒绝的不能只是内容损坏。
    for (path, kind, key) in
        [(h.metadata().join("index.sqlite3"), "metadata", "index"), (h.metadata().join("objects").join(digest), KIND, GAME)]
    {
        let kept = h.0.path().join("original");
        move_fixture(&path, &kept)?;
        fs::copy(&kept, &path).with_context(|| format!("构造同名副本 {}", path.display()))?;
        unavailable(kind, key)?;
        assert_eq!(saved(&h)?, mark);
        move_fixture(kept, path)?;
    }
    Ok(())
}

#[test]
fn legacy_reopens_without_certifying_an_unattested_volume() -> Result {
    let (h, mut mark) = initialized()?;
    let head = h.current_digest(KIND, GAME)?;
    legacy(&mut mark)?;
    set_marker(&h, &mark)?;
    h.json(&["ui-metadata", "status"])?;
    assert_eq!(saved(&h)?, mark, "普通查询不能代替独占升级");
    h.ok(&[], None)?;
    assert_eq!(saved(&h)?, mark, "设备号相同也不能为没有独立来源的卷签发永久见证");
    assert_eq!(h.current_digest(KIND, GAME)?, head);
    Ok(())
}

#[test]
fn renumbered_legacy_requires_independent_volume_proof_and_intact_objects() -> Result {
    let (h, mut mark) = initialized()?;
    // 卷见证来自改号前的正常运行，不从改号后的旧库倒推。
    let origin = legacy(&mut mark)?;
    let attested = origin.strip_prefix("ext:");
    renumber(&h, &mut mark)?;
    let args = ["ui-metadata", "migrate-volume"];
    h.ok(&[], None)?;
    h.reject(&[args[0], args[1], "00000000-0000-4000-8000-000000000001"])?;
    assert_eq!(saved(&h)?, mark);
    // tmpfs 没有历史磁盘 UUID 可提供；正向迁移另在 ext4 临时目录运行。
    let Some(uuid) = attested else { return Ok(()) };
    let migrate = [args[0], args[1], uuid];
    // 已有桌面会话时，即使原卷证明正确也不能在共享租约内发布新标记。
    let lease = fs::File::open(h.root().join("locations/sessions")).context("打开布局会话锁")?;
    lease.lock_shared().context("保持活动会话")?;
    h.reject(&migrate)?;
    drop(lease);
    // 原卷证明不能代替单个对象的摘要校验；拒绝后仍能用原始字节重试。
    let digest = h.current_digest(KIND, GAME)?.context("受保护对象")?;
    let object = h.metadata().join("objects").join(digest);
    let bytes = read_fixture(&object)?;
    write_fixture(&object, b"changed")?;
    h.reject(&migrate)?;
    assert_eq!(saved(&h)?, mark);
    write_fixture(object, &bytes)?;
    // 升级不重写数据库，包括代次、历史和安装回执；测试直接比较 SQLite 原字节。
    let index = h.metadata().join("index.sqlite3");
    let before = read_fixture(&index)?;
    assert_eq!(h.json(&migrate)?["verified"], true);
    assert_eq!(read_fixture(index)?, before);
    assert_eq!(saved(&h)?["version"], 2);
    assert_eq!(row(&h.check()?, KIND, GAME)["state"], "consistent");
    Ok(())
}

pub(super) fn download_witness(h: &Home) -> Result<PathBuf> {
    let entries = fs::read_dir(h.root().join("locations"))?;
    for entry in entries {
        let entry = entry?;
        // 该夹具只有一个活动根；只从下载宿主独立写下的控制文件取证。
        if entry.file_name().as_encoded_bytes().starts_with(b"download-volume-") {
            return Ok(entry.path());
        }
    }
    Err(std::io::Error::other("下载宿主没有登记卷见证").into())
}

// 只替换卷证据，保留相同设备号和根 inode，确认旧号不能掩盖换卷。
pub(super) fn foreign_witness(original: &[u8]) -> Result<Vec<u8>> {
    let mut proof: Value = serde_json::from_slice(original)?;
    proof["volume"] = json!("foreign-volume");
    Ok(serde_json::to_vec(&proof)?)
}

// 从真实下载启动取得卷见证，再模拟上次启动留下的设备号；不挂载真实磁盘。
#[test]
fn startup_upgrades_legacy_from_a_previously_observed_volume() -> Result {
    let (h, mut mark) = initialized()?;
    let head = h.current_digest(KIND, GAME)?;
    let old = renumber(&h, &mut mark)?;
    assert!(h.json(&["download-center-host"])?["socket"].is_string());
    let path = download_witness(&h)?;
    let original = read_fixture(&path)?;
    let proof: Value = serde_json::from_slice(&original)?;
    assert!(proof["devices"].as_array().context("卷见证缺少已认证编号")?.contains(&json!(old)));
    legacy(&mut mark)?;
    set_marker(&h, &mark)?;

    // 核对错误的卷见证和普通查询都不发布标记；随后只靠启动入口完成迁移。
    // 移除旧版标记的卷字段不会清掉另一份在宿主启动时签发的见证。
    write_fixture(&path, foreign_witness(&original)?)?;
    h.ok(&[], None)?;
    assert_eq!(saved(&h)?, mark);
    write_fixture(path, original)?;
    assert_eq!(row(&h.check()?, "metadata", "index")["state"], "unavailable");
    assert_eq!(saved(&h)?, mark);

    h.ok(&[], None)?;
    assert_eq!(saved(&h)?["version"], 2);
    assert_eq!(h.current_digest(KIND, GAME)?, head);
    assert_eq!(row(&h.check()?, KIND, GAME)["state"], "consistent");
    Ok(())
}
