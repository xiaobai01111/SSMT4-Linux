//! 从两次真实配置提交取得同一键的两代；不把普通 .bak 或同内容的替身当作可信上一代。
use super::{Home, Result, Value, home_games, json, legacy_object, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
};

const KIND: &str = "config-home-games";
const APPLY: &[&str] = &["ui-metadata", "apply"];

// 两代从真实保存得出，故意保留与它们都不同的当前现场。
struct Copies {
    h: Home,
    old: String,
    latest: String,
    live: String,
}

impl Copies {
    fn new() -> Result<Self> {
        let h = Home::new()?;
        h.ok(&[], None)?;
        // 增添候选后只变更选择，让两个世代覆盖同一份业务范围。
        for (verb, id) in [("select", "alpha"), ("add", "beta"), ("add", "outside")] {
            h.json(&["ui-preferences", "home-games", verb, id])?;
        }
        let old = h.current_digest(KIND, "global")?.context("上一代未登记")?;
        h.json(&["ui-preferences", "home-games", "select", "beta"])?;
        let latest = h.current_digest(KIND, "global")?.context("最新代未登记")?;
        assert_ne!(old, latest);
        // 未经确认的现场还有私有字段，公开投影和整份备份不能互换。
        let before = fs::read_to_string(h.conf())?;
        assert!(before.contains("home_game_selected=beta\n"));
        let live = before.replace("home_game_selected=beta\n", "home_game_selected=outside\n") + "api_token=live-fixture\n";
        write_fixture(h.conf(), &live)?;
        let backup = h.conf().with_extension("bak");
        // 这里检验的是可信旧代，独立 .bak 不能成为替代来源。
        if backup.try_exists()? {
            move_fixture(backup, h.0.path().join("unused.bak"))?;
        }
        Ok(Self { h, old, latest, live })
    }

    fn object(&self, digest: &str) -> PathBuf {
        self.h.metadata().join("objects").join(digest)
    }

    fn damage(&self) -> Result {
        // 保留登记关系，只损坏最新对象正文。
        write_fixture(self.object(&self.latest), b"damaged latest")
    }

    fn index(&self) -> Result<Connection> {
        // 故障注入读写固定库，但不用会触发结算的正式引导。
        Ok(Connection::open_with_flags(self.h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?)
    }

    fn select(&self) -> Result {
        let report = self.h.check()?;
        // 当前代不可用时不允许接受现场来隐藏证据缺口。
        assert_eq!(home_games(&report)["actions"], json!([]));
        self.h.choose_item(&report, previous(&report, KIND, "global").context("缺少上一代恢复选项")?, "restore")
    }
}

fn previous<'a>(r: &'a Value, kind: &str, key: &str) -> Option<&'a Value> {
    // 同名项也可能来自独立文件，恢复按钮必须属于可信的上一代。
    let items = r["items"].as_array()?;
    items.iter().find(|i| i["kind"] == kind && i["key"] == key && i["source"] == "previous" && i["actions"] == json!(["restore"]))
}

#[test]
fn explicit_previous_restore_preserves_live_original_and_does_not_rotate_damage_into_history() -> Result {
    let f = Copies::new()?;
    // 健康当前代优先，损坏后也没有自动回滚或接受操作。
    assert!(previous(&f.h.check()?, KIND, "global").is_none());
    f.damage()?;
    let r = f.h.check()?;
    let row = previous(&r, KIND, "global").context("不能选取有效旧代")?;
    assert_eq!(row["generation"], home_games(&r)["generation"]);
    let rejected =
        f.h.run(&["ui-metadata", "plan"], Some(&json!({"reportId":r["reportId"],"items":[{"id":row["id"],"action":"accept"}]})))?;
    assert!(!rejected.status.success());
    f.select()?;
    // 未发布前可取消；私有字段、当前摘要和整份现场都不动。
    assert_eq!(f.h.json(&["ui-metadata", "cancel"])?["pending"], false);
    assert_eq!(read_fixture(f.h.conf())?, f.live.as_bytes());
    assert_eq!(f.h.current_digest(KIND, "global")?, Some(f.latest.clone()));
    f.select()?;
    let result = f.h.json(APPLY)?;
    assert_eq!(result["pending"], false);
    assert_eq!(result["planProgress"]["phase"], "settled");
    // 读回实际首页设置，不以结果缓存的通过状态代替业务成功。
    assert_eq!(home_games(&result)["state"], "consistent");
    assert_eq!(f.h.json(&["ui-preferences", "home-games"])?["selected"], "alpha");
    let restored = fs::read_to_string(f.h.conf())?;
    assert!(restored.contains("api_token=live-fixture\n"));
    // 恢复应留下一份原件，并保留私有字段而不是将它导入对象库。
    let mut kept = Vec::new();
    for dir in fs::read_dir(f.h.conf().parent().context("配置目录")?)? {
        let dir = dir?;
        if dir.file_name().as_encoded_bytes().starts_with(b".ssmt4-recovery-") {
            kept.push(read_fixture(dir.path().join("global.conf"))?);
        }
    }
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0], f.live.as_bytes());
    assert_eq!(read_fixture(f.object(&f.latest))?, b"damaged latest");
    // 不能将坏当前代从头部换到可信上一代，第二次回放也无新动作。
    let (current, older): (String, Option<String>) =
        f.h.index()?.query_row("SELECT current,previous FROM heads WHERE kind=? AND key='global'", [KIND], |r| r.try_into())?;
    assert_eq!(current, f.old);
    assert_ne!(older.as_deref(), Some(f.latest.as_str()));
    assert_eq!(f.h.json(APPLY)?["planProgress"], result["planProgress"]);
    Ok(())
}

#[test]
fn invalid_replaced_inaccessible_or_foreign_generations_never_authorize_rollback() -> Result {
    let f = Copies::new()?;
    f.damage()?;
    let old = f.object(&f.old);
    let original = f.h.0.path().join("original");
    let bytes = read_fixture(&old)?;
    // 坏字节和同字节的新 inode 均不能作为原来登记的旧代。
    write_fixture(&old, b"damaged previous")?;
    assert!(previous(&f.h.check()?, KIND, "global").is_none());
    write_fixture(&old, &bytes)?;
    move_fixture(&old, &original)?;
    write_fixture(&old, bytes)?;
    assert!(previous(&f.h.check()?, KIND, "global").is_none());
    move_fixture(original, old)?;
    let current = f.object(&f.latest);
    fs::set_permissions(&current, fs::Permissions::from_mode(0o000))?;
    // 只在真实权限拒绝时检查不可读分支；root 可能合法地打开 000 文件。
    if fs::File::open(&current).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) {
        assert!(previous(&f.h.check()?, KIND, "global").is_none());
    }
    fs::set_permissions(current, fs::Permissions::from_mode(0o600))?;
    let index = f.index()?;
    // 旧代不能跨越未结回执；这是排队状态而非对象损坏的证据。
    let insert = "INSERT INTO receipts(id,kind,key,before,after) VALUES('unsettled',?1,'global',?2,?3)";
    let staged = index.execute(insert, (KIND, &f.old, &f.latest))?;
    assert_eq!(staged, 1);
    assert!(previous(&f.h.check()?, KIND, "global").is_none(), "不能绕过未结算回执");
    index.execute("DELETE FROM receipts WHERE id='unsettled'", [])?;
    // 未知格式和明确的逻辑删除各自拒绝旧代，不触碰当前现场。
    index.execute("UPDATE heads SET format=2 WHERE kind=?", [KIND])?;
    assert!(previous(&f.h.check()?, KIND, "global").is_none());
    index.execute("UPDATE heads SET format=1,current=NULL WHERE kind=?", [KIND])?;
    assert!(previous(&f.h.check()?, KIND, "global").is_none(), "明确删除不能复活旧数据");
    index.execute("UPDATE heads SET current=? WHERE kind=?", (&f.latest, KIND))?;
    // 摘要有效的异域对象也不能证明这个首页键的旧内容。
    let invalid = legacy_object(&f.h, &index, &json!({"formatVersion":1,"scope":"other","fields":{"home_game_selected":"alpha"}}))?;
    index.execute("UPDATE heads SET previous=? WHERE kind=?", (invalid, KIND))?;
    assert!(previous(&f.h.check()?, KIND, "global").is_none(), "摘要正确不能替代业务身份");
    assert_eq!(read_fixture(f.h.conf())?, f.live.as_bytes());
    Ok(())
}

#[test]
fn confirmed_previous_plan_expires_if_objects_or_target_change_before_publication() -> Result {
    for change in ["current-repaired", "current-damaged-again", "old-replaced", "target-edited", "target-extra-edit", "target-replaced"] {
        let f = Copies::new()?;
        change_after_confirmation(&f, change)?;
        let live = read_fixture(f.h.conf())?;
        // 旧确认不能写现场或推进可信头；排队本身仍能取消。
        let fail = f.h.run(APPLY, None)?;
        assert!(!fail.status.success() && fail.stdout.is_empty(), "{change}: {fail:?}");
        assert_eq!(read_fixture(f.h.conf())?, live);
        assert_eq!(f.h.current_digest(KIND, "global")?, Some(f.latest));
        assert_eq!(f.h.json(&["ui-metadata", "cancel"])?["pending"], false);
    }
    Ok(())
}

fn change_after_confirmation(f: &Copies, change: &str) -> Result {
    let current = f.object(&f.latest);
    let old = f.object(&f.old);
    let clean = read_fixture(&current)?;
    f.damage()?;
    f.select()?;
    // 校验三方各自的正文和文件身份，只有排队之后才制造差异。
    match change {
        "current-repaired" => write_fixture(current, clean)?,
        "current-damaged-again" => write_fixture(current, b"different damage")?,
        "old-replaced" => {
            let held = f.h.0.path().join("saved");
            move_fixture(&old, &held)?;
            fs::copy(held, old)?;
        }
        "target-edited" => write_fixture(f.h.conf(), f.live.replace("home_game_selected=outside", "home_game_selected=beta"))?,
        "target-extra-edit" => write_fixture(f.h.conf(), f.live.replace("api_token=live-fixture", "api_token=later-fixture"))?,
        _ => {
            let held = f.h.0.path().join("live");
            move_fixture(f.h.conf(), &held)?;
            fs::copy(held, f.h.conf())?;
        }
    }
    Ok(())
}

#[test]
fn game_config_previous_survives_interrupted_settlement_without_replaying_publication() -> Result {
    let h = Home::new()?;
    h.bind_roots()?;
    let games = h.root().join("config/games");
    fs::create_dir_all(&games)?;
    let conf = games.join("sample.conf");
    let text = |quality: &str| format!("version=2\ngame_id=sample\nquality={quality}\napi_token=fixture-secret\n");
    write_fixture(&conf, text("first"))?;
    h.ok(&[], None)?;
    let old = h.current_digest("config-game", "sample")?.context("游戏配置未登记")?;
    // 通过显式接受才将手工新值变为可信当前代。
    write_fixture(&conf, text("second"))?;
    let r = h.check()?;
    let current = r["items"]
        .as_array()
        .context("报告缺少项目")?
        .iter()
        .find(|i| i["kind"] == "config-game" && i["key"] == "sample" && i["source"] == "trusted")
        .context("缺少当前游戏配置")?;
    h.choose_item(&r, current, "accept")?;
    h.json(APPLY)?;
    let latest = h.current_digest("config-game", "sample")?.context("游戏配置缺少最新代")?;
    assert_ne!(old, latest);
    let object = h.metadata().join("objects").join(&latest);
    let clean = read_fixture(&object)?;
    // 先在真实目录损坏当前对象，再让用户选择同键上一代。
    write_fixture(&object, b"damaged latest")?;
    write_fixture(&conf, text("outside"))?;
    let r = h.check()?;
    h.choose_item(&r, previous(&r, "config-game", "sample").context("找不到游戏配置的上一代")?, "restore")?;
    let index = Connection::open_with_flags(h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // 将故障限于结算；文件发布和首次读回仍由真正的助手完成。
    index.execute_batch("CREATE TRIGGER stop_finish BEFORE DELETE ON steps BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
    h.reject(APPLY)?;
    let published = read_fixture(&conf)?;
    let contents = std::str::from_utf8(&published)?;
    assert!(contents.contains("quality=first\n") && contents.contains("api_token=fixture-secret\n"));
    let identity = fs::metadata(&conf)?.ino();
    assert_eq!(h.current_digest("config-game", "sample")?.as_deref(), Some(latest.as_str()));
    index.execute_batch("DROP TRIGGER stop_finish")?;
    // 现场已发布不代表可以接受不同的旧代证据；恢复健康当前对象也会使原确认失效。
    write_fixture(&object, clean)?;
    h.reject(APPLY)?;
    assert_eq!(h.current_digest("config-game", "sample")?.as_deref(), Some(latest.as_str()));
    assert_eq!(h.json(&["ui-metadata", "status"])?["pending"], true);
    assert_eq!(fs::metadata(&conf)?.ino(), identity);
    assert_eq!(read_fixture(conf)?, published);
    Ok(())
}

#[test]
fn missing_latest_and_independent_backup_resume_only_the_selected_previous() -> Result {
    let f = Copies::new()?;
    // 单独让当前对象缺失，不把未验证的缺失笼统记作内容损坏。
    move_fixture(f.object(&f.latest), f.h.0.path().join("absent-object"))?;
    let backup = f.h.conf().with_extension("bak");
    let bytes = f.live.replace("home_game_selected=outside", "home_game_selected=beta");
    write_fixture(&backup, &bytes)?;
    let r = f.h.check()?;
    let items = r["items"].as_array().context("缺少恢复项")?;
    let bak = items.iter().find(|i| i["kind"] == KIND && i["source"] == "backup").context("缺少独立备份")?;
    let old = previous(&r, KIND, "global").context("最新对象在原卷确认缺失时，上一代应单独可选")?;
    // 两个候选拥有不同身份；同一业务键不能同时选取相邻备份和旧代。
    assert_ne!(bak["id"], old["id"]);
    let both = json!({"reportId":r["reportId"],"items":[{"id":bak["id"],"action":"restore"},{"id":old["id"],"action":"restore"}]});
    assert!(!f.h.run(&["ui-metadata", "plan"], Some(&both))?.status.success());
    f.h.choose_item(&r, old, "restore")?;
    let index = f.index()?;
    index.execute_batch("CREATE TRIGGER stop_finish BEFORE DELETE ON steps BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
    f.h.reject(APPLY)?;
    let inode = fs::metadata(f.h.conf())?.ino();
    // 检查真实读回时头还没结算；重试只结算而不换下刚发布的 inode。
    assert_eq!(f.h.json(&["ui-preferences", "home-games"])?["selected"], "alpha");
    assert_eq!(f.h.current_digest(KIND, "global")?.as_deref(), Some(f.latest.as_str()));
    index.execute_batch("DROP TRIGGER stop_finish")?;
    let result = f.h.json(APPLY)?;
    assert_eq!(result["planProgress"]["phase"], "settled");
    assert_eq!(f.h.current_digest(KIND, "global")?, Some(f.old));
    assert_eq!(fs::metadata(f.h.conf())?.ino(), inode);
    assert_eq!(read_fixture(backup)?, bytes.as_bytes());
    Ok(())
}

fn exhausted_home_game_sources(live_is_valid: bool) -> Result {
    let f = Copies::new()?;
    let backup = f.h.conf().with_extension("bak");
    // 验证起先有合法备份，才能将后面的拒绝归因于证据耗尽。
    write_fixture(&backup, f.live.replace("home_game_selected=outside", "home_game_selected=alpha"))?;
    let baseline = f.h.check()?;
    assert!(baseline["items"].as_array().unwrap().iter().any(|item| {
        item["kind"] == KIND && item["key"] == "global" && item["source"] == "backup" && item["actions"] == json!(["restore"])
    }));
    let heads = f.h.head_versions(KIND, "global")?;
    assert_eq!(heads.0, f.latest);
    assert_eq!(heads.1.as_deref(), Some(f.old.as_str()));
    // 让当前、上一代与相邻备份都不可用，保留分别制造的真实字节。
    let latest = f.object(&f.latest);
    let previous = f.object(&f.old);
    f.damage()?;
    write_fixture(&previous, b"damaged previous")?;
    write_fixture(&backup, b"version=2\nhome_game_selected=alpha\nincomplete")?;
    let live = f.h.conf();
    if !live_is_valid {
        write_fixture(&live, b"version=2\nhome_game_selected=outside\napi_token=live-fixture\nincomplete")?;
    }
    // 区分原件、各候选的 inode 与内容，检测重试时任何悄然合成。
    let evidence = [&live, &latest, &previous, &backup].into_iter().map(file_evidence).collect::<Result<Vec<_>>>()?;
    // 没有可信副本也可业务只读；语法损坏则必须给真实错误而不是默认值。
    let read = ["ui-preferences", "home-games"];
    if live_is_valid {
        assert_eq!(f.h.json(&read)?, json!({"ids":["alpha","beta","outside"],"selected":"outside"}));
    } else {
        let error = f.h.run(&read, None)?;
        assert!(!error.status.success() && error.stdout.is_empty());
        assert!(String::from_utf8_lossy(&error.stderr).contains("缺少等号"));
    }

    let report = f.h.check()?;
    let rows = report["items"].as_array().unwrap().iter().filter(|item| item["kind"] == KIND && item["key"] == "global");
    assert_eq!(rows.collect::<Vec<_>>(), vec![home_games(&report)], "不得用旧代、相邻备份或整文件备份冒充可恢复来源");
    let row = home_games(&report);
    // 同为不可恢复，可读现场和坏原件仍需要不同的业务说明。
    assert_eq!(row["state"], "unavailable");
    assert_eq!(row["actions"], json!([]));
    let reason = if live_is_valid { "homeConfigReadableNoCopy" } else { "homeConfigInvalidNoCopy" };
    assert_eq!(row["reason"], format!("dataRecovery.reason.{reason}"));
    assert!(!report.to_string().contains("live-fixture"));
    // 两种写入方向必须在真正的计划入口拒绝，而非只藏掉按钮。
    for action in ["restore", "accept"] {
        let request = json!({"reportId":report["reportId"],"items":[{"id":row["id"],"action":action}]});
        let refused = f.h.run(&["ui-metadata", "plan"], Some(&request))?;
        assert!(!refused.status.success() && refused.stdout.is_empty());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("方向不可用"));
    }
    // 再走正式启动，不把只读报告不改文件当作启动安全的证据。
    let startup = f.h.run(&[], None)?;
    assert_eq!(startup.status.success(), live_is_valid, "{startup:?}");
    assert!(live_is_valid || String::from_utf8_lossy(&startup.stderr).contains("缺少等号"));
    let reopened = f.h.check()?;
    assert_eq!(home_games(&reopened), row);
    assert_eq!(reopened["pending"], false);
    assert!(reopened["planProgress"].is_null());
    assert_eq!(f.h.head_versions(KIND, "global")?, heads);
    // 既不能产生新动作也不能创建保全影像：没有权力发布任何文件。
    assert_eq!([&live, &latest, &previous, &backup].into_iter().map(file_evidence).collect::<Result<Vec<_>>>()?, evidence);
    assert_eq!(f.index()?.query_row("SELECT count(*) FROM steps", [], |r| r.get::<_, i64>(0))?, 0);
    for entry in fs::read_dir(live.parent().context("配置目录")?)? {
        assert!(!entry?.file_name().as_encoded_bytes().starts_with(b".ssmt4-recovery-"));
    }
    Ok(())
}

fn file_evidence(path: impl AsRef<std::path::Path>) -> Result<(u64, u64, Vec<u8>)> {
    // inode 只在所在设备内唯一；也检查完整原文以识别原地编辑。
    let stat = fs::metadata(path.as_ref())?;
    Ok((stat.dev(), stat.ino(), read_fixture(path)?))
}

#[test]
fn exhausted_sources_keep_a_readable_external_home_selection_without_implicitly_trusting_it() -> Result {
    exhausted_home_game_sources(true)
}

#[test]
fn exhausted_sources_do_not_publish_defaults_for_an_invalid_home_selection_document() -> Result {
    exhausted_home_game_sources(false)
}

#[test]
fn isolated_business_database_failure_preserves_its_evidence_and_allows_config_writes_and_recovery() -> Result {
    use super::business_db::{db, row};

    let h = Home::new()?;
    h.ok(&[], None)?;
    assert_eq!(h.json(&["ui-preferences", "home-games", "select", "first"])?["selected"], "first");
    assert_eq!(h.json(&["ui-preferences", "home-games", "add", "outside"])?["ids"], json!(["first", "outside"]));
    h.ok(&["ui-migoto", "save"], Some(&json!({"enabled":true})))?;
    assert_eq!(h.json(&["ui-migoto", "read"])?["enabled"], true);
    // 业务库健康时建立实际数据的可信版本，避免坏库拒绝只因没有初始化。
    let heads = [h.head_versions("database", "schema")?, h.head_versions("migoto_global", "1")?];
    let objects = heads.each_ref().map(|head| h.metadata().join("objects").join(&head.0));
    let protected = [&objects[0], &objects[1]].into_iter().map(file_evidence).collect::<Result<Vec<_>>>()?;
    let database = db(&h);
    let mut healthy = read_fixture(&database)?;
    assert!(healthy.starts_with(b"SQLite format 3\0"));
    assert!(!database.with_extension("sqlite3-wal").try_exists()? && !database.with_extension("sqlite3-journal").try_exists()?);
    // 损坏原库头而非替换整个位置，确保测试的是文件内容校验。
    healthy[..16].fill(0);
    write_fixture(&database, &healthy)?;
    let read = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let error = read.query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0)).expect_err("损坏的库头仍可打开");
    assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::NotADatabase));
    let closed = read.close();
    closed.map_err(|(_, error)| error)?;
    let broken = file_evidence(&database)?;
    // SQLite 自身的拒绝是对照；恢复报告还需隔离影响范围及动作选项。
    let fault = h.check()?;
    let schema = row(&fault, "database", "schema");
    assert_eq!(schema["state"], "unavailable");
    assert_eq!(schema["actions"], json!([]));
    assert!(schema["reason"].as_str().is_some_and(|s| s.contains("NotADatabase") || s.contains("file is not a database")));
    let blocked = h.run(&["ui-migoto", "save"], Some(&json!({"enabled":false})))?;
    assert!(!blocked.status.success() && blocked.stdout.is_empty());
    assert_eq!(file_evidence(&database)?, broken);

    // 正常设置与显式离线恢复都使用原配置，不借坏库生存，也不修补坏库。
    h.json(&["ui-preferences", "language", "en"])?;
    let conf = fs::read_to_string(h.conf())?;
    assert!(conf.contains("language=en\n"));
    write_fixture(h.conf(), conf.replace("home_game_selected=first", "home_game_selected=outside"))?;
    assert_eq!(h.json(&["ui-preferences", "home-games"])?["selected"], "outside");
    let report = h.check()?;
    h.choose_item(&report, home_games(&report), "restore")?;
    let published = h.json(APPLY)?;
    // 恢复只结算全局设置，受损业务库和其他可信头仍原样留存。
    assert_eq!(published["planProgress"]["phase"], "settled");
    assert_eq!(published["planProgress"]["items"], json!([{"kind":KIND,"key":"global","verified":true}]));
    assert_eq!(h.json(&["ui-preferences", "home-games"])?["selected"], "first");
    assert_eq!(h.json(&["ui-preferences"])?["language"], "en");
    assert_eq!(row(&published, "database", "schema"), schema);
    assert_eq!(file_evidence(&database)?, broken);
    assert_eq!([h.head_versions("database", "schema")?, h.head_versions("migoto_global", "1")?], heads);
    assert_eq!([&objects[0], &objects[1]].into_iter().map(file_evidence).collect::<Result<Vec<_>>>()?, protected);
    Ok(())
}
