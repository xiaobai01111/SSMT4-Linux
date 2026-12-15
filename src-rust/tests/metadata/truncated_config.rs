//! 损坏的现场与确认缺失是两件事。通过真实助手恢复，只读核对原文件、回执和未选范围。
use super::{Home, Result, Value, json, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

const CHECK: &[&str] = &["ui-metadata", "status"];
const APPLY: &[&str] = &["ui-metadata", "apply"];
// 原件刻意截断，候选则保留 CRLF；逐字节核对能发现重写和私有字段丢失。
const BROKEN: &str = "version=2\nlanguage=en\napi_token=live-sensitive-fixture\ntrunca";
const BACKUP: &str = "version=2\r\nlanguage=en\r\ntheme=light\r\napi_token=backup-sensitive-fixture\r\n";

fn item<'a>(report: &'a Value, kind: &str, source: &str) -> Option<&'a Value> {
    // 单个业务项可有多种来源，不能只按 kind 取第一条作为还原授权。
    report["items"].as_array()?.iter().find(|r| r["kind"] == kind && r["source"] == source)
}

fn full(h: &Home) -> Result<Value> {
    let report = h.check()?;
    // 预览只公开行动能力，整份候选和现场都含有不能回显的字段。
    let target = item(&report, "config-home-games", "fullBackup").context("未提供单独的全局整份还原")?;
    assert_eq!(target["actions"], json!(["restore"]));
    assert_eq!(target["state"], "corrupted");
    assert!(!report.to_string().contains("sensitive-fixture"));
    Ok(report)
}

fn select_full(h: &Home, report: &Value) -> Result {
    // 用真实报表签发本轮授权；不在测试里自行拼出对象摘要。
    h.choose_item(report, item(report, "config-home-games", "fullBackup").context("缺少全局备份")?, "restore")
}

fn no_full(h: &Home) -> Result {
    assert!(!item(&h.check()?, "config-home-games", "fullBackup").is_some_and(|r| r["actions"] == json!(["restore"])));
    Ok(())
}

fn check_original(live: &Path, inode: u64, bytes: &[u8]) -> Result {
    // 保全必须是原 inode、原字节和私有目录，而不是同内容的新副本。
    let mut count = 0;
    for entry in fs::read_dir(live.parent().context("配置无父目录")?)? {
        let dir = entry?;
        if dir.file_name().as_encoded_bytes().starts_with(b".ssmt4-recovery-") {
            let kept = dir.path().join(live.file_name().context("配置无文件名")?);
            if kept.try_exists()? {
                assert_eq!(fs::metadata(kept.as_path())?.ino(), inode);
                assert_eq!(read_fixture(kept)?, bytes);
                assert_eq!(dir.metadata()?.mode() & 0o077, 0);
                count += 1;
            }
        }
    }
    assert_eq!(count, 1, "应只保全一次真正的原件");
    Ok(())
}

fn global() -> Result<Home> {
    // 建立健康可信头后再替换档案，才能验证恢复不会伪造新历史。
    let h = Home::new()?;
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "home-games", "select", "earlier"])?;
    write_fixture(h.conf().with_extension("bak"), BACKUP)?;
    write_fixture(h.conf(), BROKEN)?;
    Ok(h)
}

#[test]
fn confirmed_whole_backup_without_home_fields_restores_only_the_global_file() -> Result {
    let h = global()?;
    // 独立游戏配置验证整份全局还原不能顺便处理未授权的近邻。
    let games = h.root().join("config/games");
    fs::create_dir_all(&games)?;
    let other = games.join("neighbor.conf");
    let untouched = b"version=2\ngame_id=neighbor\nquality=other\n";
    write_fixture(&other, untouched)?;
    let before = fs::metadata(h.conf())?.ino();
    let backup = h.conf().with_extension("bak");
    let identity = fs::metadata(&backup)?.ino();
    let report = full(&h)?;
    let selected = item(&report, "config-home-games", "fullBackup").unwrap();
    let neighbor = item(&report, "config-game", "trusted").context("缺少独立游戏配置")?;
    let mixed =
        json!({"reportId":report["reportId"],"items":[{"id":selected["id"],"action":"restore"},{"id":neighbor["id"],"action":"accept"}]});
    assert_eq!(h.run(&["ui-metadata", "plan"], Some(&mixed))?.status.code(), Some(1));
    assert_eq!(h.json(CHECK)?["pending"], false);
    // 普通字段写入不能把无法解析的文档原地归零。
    h.reject(&["ui-preferences", "theme", "dark"])?;
    select_full(&h, &report)?;
    // 未发布前取消不触碰原件；下一个计划须重新核对报告。
    assert_eq!(h.json(&["ui-metadata", "cancel"])?["pending"], false);
    assert_eq!(read_fixture(h.conf())?, BROKEN.as_bytes());
    select_full(&h, &full(&h)?)?;
    let settled = h.json(APPLY)?;
    assert_eq!(settled["planProgress"]["phase"], "settled");
    // 备份有合法主题但无首页字段；不可用之前的投影填充缺项。
    assert_eq!(h.json(&["ui-preferences"])?["theme"], "light");
    assert_eq!(h.json(&["ui-preferences", "home-games"])?["ids"], json!([]));
    assert_eq!(read_fixture(h.conf())?, BACKUP.as_bytes());
    assert_eq!(read_fixture(&backup)?, BACKUP.as_bytes());
    assert_eq!(fs::metadata(backup)?.ino(), identity);
    assert_eq!(read_fixture(other)?, untouched);
    // 再执行同一入口不能重新替换文件或创建第二份保全。
    let restored = fs::metadata(h.conf())?.ino();
    h.json(APPLY)?;
    assert_eq!(fs::metadata(h.conf())?.ino(), restored);
    check_original(&h.conf(), before, BROKEN.as_bytes())?;
    // 恢复库不能得到包含凭据的整份全局文档；独立 .bak 与同卷原件不在对象库里。
    for path in fs::read_dir(h.metadata().join("objects"))? {
        let entry = path?;
        if entry.file_type()?.is_file() {
            assert!(!String::from_utf8_lossy(&read_fixture(entry.path())?).contains("sensitive-fixture"));
        }
    }
    assert!(!settled.to_string().contains("sensitive-fixture"));
    Ok(())
}

#[test]
fn new_file_or_changed_bytes_in_either_position_invalidate_whole_backup_consent() -> Result {
    for (backup, replace) in [(true, false), (true, true), (false, false), (false, true)] {
        // 备份和现场独立绑定，对每一方分别模拟改字节和换 inode。
        let h = global()?;
        select_full(&h, &full(&h)?)?;
        let path = if backup { h.conf().with_extension("bak") } else { h.conf() };
        if replace {
            move_fixture(&path, h.root().join("original"))?;
            fs::copy(h.root().join("original"), &path)?;
        } else {
            let text = fs::read_to_string(&path)?;
            write_fixture(&path, text.replace("sensitive-fixture", "changed-field"))?;
        }
        let original = read_fixture(h.conf())?;
        let changed = read_fixture(&path)?;
        // 发布拒绝保留整个待办，直到用户能明确取消。
        h.reject(APPLY)?;
        assert_eq!(h.json(CHECK)?["pending"], true);
        assert_eq!(read_fixture(h.conf())?, original);
        assert_eq!(read_fixture(path)?, changed);
        assert_eq!(h.json(&["ui-metadata", "cancel"])?["pending"], false);
    }
    Ok(())
}

#[test]
fn unknown_format_missing_or_unverified_backups_never_authorize_whole_file_replacement() -> Result {
    let h = global()?;
    let backup = h.conf().with_extension("bak");
    fs::remove_file(&backup)?;
    no_full(&h)?;
    h.reject(&["ui-preferences", "theme", "light"])?;
    // 空文档、坏字段、其他用途及未知版本都不是可验证的候选。
    for bytes in ["", "version=2\nlanguage=**\n", "version=2\ngame_id=other\n", "version=9\nlanguage=en\n", BROKEN] {
        write_fixture(&backup, bytes)?;
        no_full(&h)?;
        assert_eq!(read_fixture(h.conf())?, BROKEN.as_bytes());
    }
    fs::remove_file(&backup)?;
    // 即使符号链接指向完好的正文，也不证明这份路径获准读取。
    let elsewhere = h.root().join("private");
    write_fixture(&elsewhere, BACKUP)?;
    std::os::unix::fs::symlink(&elsewhere, &backup)?;
    no_full(&h)?;
    assert_eq!(read_fixture(&elsewhere)?, BACKUP.as_bytes());
    fs::remove_file(&backup)?;
    write_fixture(&backup, BACKUP)?;
    // 不支持的现场或合法不同用途现场都不是可覆盖的损坏原件。
    for bytes in ["version=9\ntheme=dark\n", "version=9\ntrunca", "version=2\ngame_id=other\ntrunca", "version=2\ntheme=light\n"] {
        write_fixture(h.conf(), bytes)?;
        no_full(&h)?;
        assert_eq!(read_fixture(h.conf())?, bytes.as_bytes());
    }
    fs::remove_file(h.conf())?;
    // 原件缺失与损坏不同：不能凭同名备份创建未知来源的文档。
    no_full(&h)?;
    assert!(!h.conf().try_exists()?);
    Ok(())
}

#[test]
fn recovery_rechecks_the_complete_file_after_publication_before_settling() -> Result {
    let h = global()?;
    select_full(&h, &full(&h)?)?;
    // 人为卡住已发布阶段的回执，暴露下一轮读回而不再替换内容的路径。
    let i = Connection::open_with_flags(h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    i.execute_batch("CREATE TRIGGER cut BEFORE UPDATE OF done ON steps BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
    h.reject(APPLY)?;
    assert_eq!(read_fixture(h.conf())?, BACKUP.as_bytes());
    i.execute_batch("DROP TRIGGER cut")?;
    // 首页业务投影相同，其他字段不同；即使文件已发布，也不能以空首页投影代替整份回读。
    let edited = BACKUP.replace("theme=light", "theme=dark");
    write_fixture(h.conf(), &edited)?;
    h.reject(APPLY)?;
    let pending = h.json(CHECK)?;
    assert_eq!(pending["pending"], true);
    assert_ne!(pending["planProgress"]["phase"], "settled");
    assert_eq!(read_fixture(h.conf())?, edited.as_bytes());
    assert_eq!(read_fixture(h.conf().with_extension("bak"))?, BACKUP.as_bytes());
    Ok(())
}

#[test]
fn truncated_game_only_settles_public_fields_and_no_source_never_recovers_defaults() -> Result {
    for source in ["trusted", "backup", "none"] {
        let h = Home::new()?;
        // 三个来源各用新的 HOME，避免测试顺序自动学到上一轮的可信游戏。
        h.bind_roots()?;
        let games = h.root().join("config/games");
        fs::create_dir_all(&games)?;
        let live = games.join("sample.conf");
        let valid = "version=2\ngame_id=sample\nquality=high\n";
        if source == "trusted" {
            write_fixture(&live, valid)?;
        }
        h.ok(&[], None)?;
        let global = read_fixture(h.conf())?;
        if source == "backup" {
            write_fixture(live.with_extension("bak"), valid)?;
        }
        // 私有字段从未进入可信副本，不能因没有字段名可列而不提示。
        let cut = "version=2\ngame_id=sample\nquality=local\napi_token=game-sensitive-fixture\nunfinished";
        write_fixture(&live, cut)?;
        let inode = fs::metadata(&live)?.ino();
        let report = h.check()?;
        let trusted = item(&report, "config-game", "trusted").context("现场未报告")?;
        assert_eq!(trusted["state"], "corrupted");
        // 没有可验证候选时不自动补默认值，连原件身份也必须保留。
        if source == "none" {
            assert_eq!(trusted["actions"], json!([]));
            assert_eq!(h.json(APPLY)?["pending"], false);
            assert_eq!(read_fixture(&live)?, cut.as_bytes());
            assert_eq!(fs::metadata(&live)?.ino(), inode);
            continue;
        }
        let row = item(&report, "config-game", source).context("缺少可验证的单游戏候选")?;
        assert_eq!(row["state"], "corrupted");
        h.choose_item(&report, row, "restore")?;
        let settled = h.json(APPLY)?;
        // 游戏只允许恢复公开字段；确认回执明确保留未验证私有段的告警。
        let verified = &settled["planProgress"]["items"][0];
        assert_eq!(verified["verified"], true);
        assert_eq!(verified["privateFieldsUnverified"], true);
        assert_eq!(settled["planProgress"]["phase"], "settled");
        assert!(!settled.to_string().contains("game-sensitive-fixture"));
        assert_eq!(h.json(CHECK)?["planProgress"], settled["planProgress"]);
        assert_eq!(read_fixture(&live)?, b"version = 3\ngame_id = \"sample\"\nquality = \"high\"\n");
        if source == "backup" {
            assert_eq!(read_fixture(live.with_extension("bak"))?, valid.as_bytes());
        }
        assert_eq!(read_fixture(h.conf())?, global);
        check_original(&live, inode, cut.as_bytes())?;
    }
    Ok(())
}

#[test]
fn zero_byte_file_needs_a_valid_source_even_without_a_previous_home_selection() -> Result {
    let h = Home::new()?;
    // 从未选择首页项目也不是放行空文件的依据。
    h.ok(&[], None)?;
    write_fixture(h.conf(), b"")?;
    let without = h.check()?;
    assert_eq!(without["mode"], "recovery");
    assert_eq!(item(&without, "config-home-games", "trusted").context("缺少首页现场状态")?["state"], "corrupted");
    assert!(item(&without, "config-home-games", "fullBackup").is_none());
    h.reject(&["ui-preferences", "theme", "dark"])?;
    assert!(read_fixture(h.conf())?.is_empty());
    let inode = fs::metadata(h.conf())?.ino();
    write_fixture(h.conf().with_extension("bak"), BACKUP)?;
    select_full(&h, &full(&h)?)?;
    assert_eq!(h.json(APPLY)?["pending"], false);
    assert_eq!(read_fixture(h.conf())?, BACKUP.as_bytes());
    check_original(&h.conf(), inode, b"")
}

#[test]
fn existing_field_only_consent_cannot_replace_a_document_that_later_becomes_corrupt() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    h.json(&["ui-preferences", "home-games", "select", "from-backup"])?;
    let backup = h.conf().with_extension("bak");
    fs::copy(h.conf(), &backup)?;
    h.json(&["ui-preferences", "home-games", "select", "current"])?;
    let normal = h.check()?;
    let narrow = item(&normal, "config-home-games", "backup").context("应提供现有按字段还原")?;
    // 先核对并排队字段计划，再损坏现场，旧确认不得升级为整份替换。
    h.choose_item(&normal, narrow, "restore")?;
    write_fixture(h.conf(), BROKEN)?;
    h.reject(APPLY)?;
    assert_eq!(read_fixture(h.conf())?, BROKEN.as_bytes());
    assert_eq!(h.json(&["ui-metadata", "cancel"])?["pending"], false);
    // 新预览的 reportId 不能与旧行动项混用。
    let report = full(&h)?;
    let old_id = json!({"reportId":report["reportId"],"items":[{"id":narrow["id"],"action":"restore"}]});
    assert_eq!(h.run(&["ui-metadata", "plan"], Some(&old_id))?.status.code(), Some(1));
    assert_eq!(h.json(CHECK)?["pending"], false);
    assert_eq!(read_fixture(h.conf())?, BROKEN.as_bytes());
    Ok(())
}

#[test]
fn a_changed_private_backup_field_invalidates_the_preview_before_it_can_be_queued() -> Result {
    let h = global()?;
    let preview = full(&h)?;
    // 单改未公开的备份字段也必须令预览失效，不能只比较 UI 看到的值。
    write_fixture(h.conf().with_extension("bak"), BACKUP.replace("backup-sensitive-fixture", "later-secret"))?;
    let id = &item(&preview, "config-home-games", "fullBackup").unwrap()["id"];
    let request = json!({"reportId":preview["reportId"],"items":[{"id":id,"action":"restore"}]});
    let refused = h.run(&["ui-metadata", "plan"], Some(&request))?;
    assert_eq!(refused.status.code(), Some(1));
    assert!(refused.stdout.is_empty());
    assert_eq!(h.json(CHECK)?["pending"], false);
    assert_eq!(read_fixture(h.conf())?, BROKEN.as_bytes());
    Ok(())
}

#[test]
fn a_legacy_game_plan_cannot_silently_publish_without_the_new_warning() -> Result {
    let h = Home::new()?;
    h.bind_roots()?;
    let games = h.root().join("config/games");
    fs::create_dir_all(&games)?;
    let path = games.join("older.conf");
    write_fixture(&path, "version=2\ngame_id=older\nquality=old\n")?;
    h.ok(&[], None)?;
    let cut = "version=2\ngame_id=older\napi_token=current-private\nunfinished";
    write_fixture(&path, cut)?;
    let r = h.check()?;
    // 先取得当前宿主签发的限权确认，再将记录还原为旧宿主写法。
    h.choose_item(&r, item(&r, "config-game", "trusted").context("缺少登记游戏")?, "restore")?;
    let i = Connection::open_with_flags(h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // 旧宿主对已读但损坏的文件只绑定 cfg1: + 摘要，没有公开字段受限还原的标记。
    assert_eq!(
        i.execute("UPDATE steps SET source=json_set(source,'$.witness','cfg1:'||substr(json_extract(source,'$.witness'),-64))", [])?,
        1
    );
    h.reject(APPLY)?;
    assert_eq!(read_fixture(&path)?, cut.as_bytes());
    assert_eq!(h.json(&["ui-metadata", "cancel"])?["pending"], false);
    // 未知版本或不同游戏的截断文档不会被较旧的受限计划覆盖。
    for doc in ["version=9\ngame_id=older\nunfinished", "version=2\ngame_id=foreign\nunfinished"] {
        write_fixture(&path, doc)?;
        let r = h.check()?;
        let row = item(&r, "config-game", "trusted").context("缺少游戏配置拒绝原因")?;
        assert_ne!(row["state"], "corrupted");
        assert_eq!(row["actions"], json!([]));
        assert_eq!(read_fixture(&path)?, doc.as_bytes());
    }
    Ok(())
}
