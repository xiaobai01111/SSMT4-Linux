//! 两卷之间退出时只可能看到前态、后态或第三值；唯有前两种能够自动结算凭据。
use super::{Home, Result, config_fixture::selected_on_disk, home_games, legacy_object, read_fixture, write_fixture};
use anyhow::Context;
use rusqlite::{Connection, params};
use std::{fs, os::unix::fs::PermissionsExt};

const FIRST: &[&str] = &["ui-preferences", "home-games", "select", "first"];
const SECOND: &[&str] = &["ui-preferences", "home-games", "select", "second"];

// 先由公开写者登记第一代，后续用例注入的均是保存第二代的故障。
fn initialized() -> Result<Home> {
    let h = Home::new()?;
    h.ok(&[], None)?;
    h.json(FIRST)?;
    Ok(h)
}

fn pending_home_games(index: &Connection) -> Result<i64> {
    let count = index.query_row("SELECT count(*) FROM receipts WHERE kind='config-home-games' AND key='global'", [], |row| row.get(0));
    Ok(count.context("统计首页游戏的未决凭据")?)
}

struct PreparedConfig {
    before: String,
    after: String,
}

#[derive(Clone, Copy, Debug)]
enum LiveConfig {
    Before,
    After,
    ThirdValue,
}

// 从两次正常保存获得真实摘要，启动时不会因夹具构造了伪对象而提前拒绝。
fn interrupted(h: &Home) -> Result<PreparedConfig> {
    h.ok(&[], None)?;
    h.json(FIRST)?;
    let before = fs::read_to_string(h.conf())?;
    h.json(SECOND)?;
    let after = fs::read_to_string(h.conf())?;
    // 后态先由业务写者发布，夹具只操作索引以模拟最后一次回执丢失。
    // 用真实写者的两个规范对象构造“已 prepare，未 finish”的持久状态。
    let path = h.metadata().join("index.sqlite3");
    let mut db = Connection::open(&path).context("打开已初始化的回执夹具索引")?;
    let tx = db.transaction().context("开始构造中断的配置写入")?;
    // 凭据引用索引内的摘要，不直接存放可编辑的配置文本。
    let (old, new): (String, String) = tx
        .query_row("SELECT previous,current FROM heads WHERE kind='config-home-games' AND key='global'", [], |row| row.try_into())
        .context("读取真实保存形成的前后摘要")?;
    // 回到 prepare 时的可信头，保留两个已经发布的内容对象。
    let rewind_head = "UPDATE heads SET current=previous,previous=NULL,generation=generation-1
         WHERE kind='config-home-games' AND key='global'";
    let rewound = tx.execute(rewind_head, []).context("将游戏关联可信头倒回 prepare 前")?;
    let add_receipt = "INSERT INTO receipts(id,kind,key,before,after) VALUES('interrupted','config-home-games','global',?,?)";
    let pending = tx.execute(add_receipt, params![old, new]).context("持久化尚未 finish 的凭据")?;
    assert_eq!((rewound, pending), (1, 1));
    let committed = tx.commit();
    committed.context("提交 prepare 中断夹具")?;
    Ok(PreparedConfig { before, after })
}

#[test]
fn interrupted_receipts_only_settle_matching_commits() -> Result {
    for state in [LiveConfig::Before, LiveConfig::After, LiveConfig::ThirdValue] {
        // 每个状态都从独立 HOME 起步，避免前一个启动先消费凭据。
        let h = Home::new()?;
        let prepared = interrupted(&h)?;
        let content: &str = match state {
            LiveConfig::Before => &prepared.before,
            LiveConfig::After => &prepared.after,
            LiveConfig::ThirdValue => "version=2\nhome_game_ids=third\nhome_game_selected=third\n",
        };
        let conflict = matches!(state, LiveConfig::ThirdValue);
        write_fixture(h.conf(), content)?;
        // 启动前记下可信头，以区分第三值冲突与误接纳后的稳定状态。
        let prior = h.head_versions("config-home-games", "global")?;
        let startup = h.run(&[], None)?;
        assert!(startup.status.success(), "{state:?}: {}", String::from_utf8_lossy(&startup.stderr));
        // 即使可以自动结算，也只能调整可信头，不能重写活动原件。
        assert_eq!(fs::read_to_string(h.conf())?, content);
        let report = h.check()?;
        assert_eq!(home_games(&report)["state"], if conflict { "changed" } else { "consistent" }, "{state:?}");
        // 前态撤销、后态确认，均应消费凭据；第三值必须留供人工决策。
        let index = h.index()?;
        let active: i64 = index.query_row("SELECT count(*) FROM receipts", [], |row| row.get(0)).context("检查启动后剩余的中断凭据")?;
        assert_eq!(active, i64::from(conflict), "{state:?}");
        if conflict {
            assert_eq!(h.head_versions("config-home-games", "global")?, prior);
        }
    }
    Ok(())
}

#[test]
fn config_is_not_published_without_its_required_receipt() -> Result {
    let h = initialized()?;
    let before = read_fixture(h.conf())?;
    // 打开夹具写连接为索引注入故障，不更改业务目录的写权限。
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    let head = || -> rusqlite::Result<(String, i64)> {
        index.query_row("SELECT current,generation FROM heads WHERE kind='config-home-games' AND key='global'", [], |r| r.try_into())
    };
    let original = head()?;
    // 只让意图记录不能持久化；不是业务已写入后才失败的结算故障。
    index.execute_batch(
        "CREATE TRIGGER refuse_prepare BEFORE INSERT ON receipts
        WHEN NEW.kind='config-home-games' BEGIN SELECT RAISE(ABORT,'fixture'); END",
    )?;
    h.reject(SECOND)?;
    assert_eq!(read_fixture(h.conf())?, before);
    assert_eq!(head()?, original);
    assert_eq!(pending_home_games(&index)?, 0);
    index.execute_batch("DROP TRIGGER refuse_prepare")?;
    // 解除故障后相同请求应只推进一代，证明上次并未偷偷发布。
    h.json(SECOND)?;
    selected_on_disk(&h, "second")?;
    assert_eq!(head()?.1, original.1 + 1);
    Ok(())
}

#[test]
fn config_saved_before_recovery_confirmation_is_not_reported_as_unsaved() -> Result {
    let h = initialized()?;
    let before = h.current_digest("config-home-games", "global")?.context("缺少首次保存的恢复点")?;
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    // 仅在结算时中断 SQLite 事务，不影响之前的业务文件发布或凭据准备。
    index.execute_batch(
        "CREATE TRIGGER refuse_confirmation BEFORE DELETE ON receipts
        WHEN OLD.kind='config-home-games' BEGIN SELECT RAISE(ABORT,'fixture'); END;",
    )?;
    assert_unprotected_write_error(&h)?;
    let saved = selected_on_disk(&h, "second")?;
    assert_eq!(h.current_digest("config-home-games", "global")?.as_ref(), Some(&before));
    assert_eq!(pending_home_games(&index)?, 1);
    index.execute_batch("DROP TRIGGER refuse_confirmation")?;
    // 用新助手消费落在两卷间的凭据，已发布的 TOML 不能再次改写。
    h.ok(&[], None)?;
    assert_eq!(fs::read_to_string(h.conf())?, saved);
    assert_eq!(home_games(&h.check()?)["state"], "consistent");
    assert_ne!(h.current_digest("config-home-games", "global")?.context("缺少重新核验后的恢复点")?, before);
    Ok(())
}

fn assert_unprotected_write_error(h: &Home) -> Result {
    // 用本次调用的操作 ID 识别结构化故障，标准错误还可能包含普通日志。
    let operation = "210ac7df-bf95-44cc-9a3d-258cd6393967";
    let output = h.command().args(SECOND).env("SSMT4_NATIVE_LOG_PIPE", "1").env("SSMT4_OPERATION_ID", operation).output()?;
    assert!(!output.status.success());
    let frame = std::str::from_utf8(&output.stderr)?
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|v| v["kind"] == "businessError")
        .context("未收到配置已保存、恢复点未确认的业务回执")?;
    assert_eq!(frame["operationId"], operation);
    assert_eq!(frame["errorCode"], "METADATA_SAVE_UNPROTECTED");
    Ok(())
}

#[test]
fn writable_parent_cannot_become_metadata_authority() -> Result {
    let h = Home::new()?;
    fs::create_dir_all(h.root())?;
    // 即使库未初始化，也不能在可被他人替换的底层目录写入可信数据。
    fs::set_permissions(h.root(), fs::Permissions::from_mode(0o777))?;
    h.reject(&[])?;
    assert!(!h.metadata().exists());
    // 命令失败且没有建库时，仍须允许只读入口展示故障。
    assert_eq!(h.check()?["mode"], "recovery");
    Ok(())
}

#[test]
fn losing_the_browser_does_not_change_a_native_restore_choice() -> Result {
    let h = initialized()?;
    let trusted = fs::read_to_string(h.conf())?;
    write_fixture(h.conf(), super::replace_first_game(&trusted, "second"))?;
    // 手动校验时页面失联，独占发布时原生配置和可信头均未变。
    let r = h.json(&["ui-metadata", "check", "--browser-unavailable"])?;
    let pending = r["items"]
        .as_array()
        .expect("校验报告应包含浏览器失联条目")
        .iter()
        .find(|v| v["kind"] == "browser")
        .expect("失联时也应单独报告浏览器数据");
    assert_eq!(pending["state"], "runtime-pending");
    assert_eq!(pending["actions"], serde_json::json!([]));
    // 计划使用失联报告生成的原生条目 id，不能换成一次正常检查的 id。
    let plan = serde_json::json!({"reportId":r["reportId"],"items":[{"id":home_games(&r)["id"],"action":"restore"}]});
    h.ok(&["ui-metadata", "plan", "--browser-unavailable"], Some(&plan))?;
    h.json(&["ui-metadata", "apply"])?;
    // CLI 应发布原生选择；没有页面不会改变本次覆盖方向。
    let restored = fs::read_to_string(h.conf())?;
    assert_eq!(restored, trusted);
    assert_eq!(h.json(&["ui-preferences", "home-games"])?["selected"], "first");
    Ok(())
}

fn old_dock_head(h: &Home) -> Result<String> {
    // 绕过当前写者构造旧全局头，而真正的对象登记仍带摘要和 inode。
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    let removed = index.execute("DELETE FROM state WHERE name='homeGamesBaseline'", []);
    assert_eq!(removed.context("还原旧版本尚无迁入标记的状态")?, 1);
    // 旧对象既有受保护的关联，也有不应重新存档或写回的普通偏好。
    let digest = legacy_object(
        h,
        &index,
        &serde_json::json!({"formatVersion":1,"scope":"global","fields":{
            "home_game_ids":"old","home_game_selected":"old","theme":"light","language":"en"
        }}),
    )?;
    let added = index.execute("INSERT INTO heads(kind,key,current,generation) VALUES('config-global','global',?,1)", [&digest]);
    assert_eq!(added.context("登记旧全局可信头夹具")?, 1);
    Ok(digest)
}

#[test]
fn legacy_dock_migration_keeps_old_heads_and_never_claims_unverified_preferences() -> Result {
    for damaged in [false, true] {
        let h = Home::new()?;
        h.ok(&[], None)?;
        let old = old_dock_head(&h)?;
        let object = h.metadata().join("objects").join(&old);
        // 同一升级场景分别验证已确认的历史关联与仅可手选的现场。
        let found = "version=2\nhome_game_ids=found\nhome_game_selected=found\ntheme=dark\n";
        if damaged {
            write_fixture(&object, b"damaged")?;
            write_fixture(h.conf(), found)?;
        } else {
            let removed = fs::remove_file(h.conf());
            removed.context("移走旧全局配置以验证只恢复游戏关联")?;
        }
        let bytes = read_fixture(&object)?;
        h.ok(&[], None)?;
        let report = h.check()?;
        assert_eq!(home_games(&report)["state"], if damaged { "added" } else { "missing" });
        assert_eq!(report["mode"], if damaged { "normal" } else { "recovery" });
        h.choose_item(&report, home_games(&report), if damaged { "accept" } else { "restore" })?;
        h.json(&["ui-metadata", "apply"])?;
        assert_eq!(h.json(&["ui-preferences", "home-games"])?["selected"], if damaged { "found" } else { "old" });
        // 写回结果只包含用户确认的游戏字段，保留现有偏好，不补写默认值。
        let live = fs::read_to_string(h.conf())?;
        if damaged {
            // 接受旧版现场不应重写用户文件。
            assert_eq!(live, found);
        } else {
            let fields = crate::config_document::parse(&live)?;
            assert!(!fields.contains_key("language") && !fields.contains_key("theme"));
        }
        assert_eq!(h.current_digest("config-global", "global")?.as_deref(), Some(old.as_str()));
        assert_eq!(read_fixture(object)?, bytes);
    }
    Ok(())
}

mod receipt_objects {
    use super::*;
    use rusqlite::OpenFlags;
    use std::os::unix::fs::MetadataExt;

    // 碰撞后改写不同内容，验证第三个规范对象不受同名冲突阻塞。
    const THIRD: &[&str] = &["ui-preferences", "home-games", "select", "third"];

    type Head = (String, Option<String>, i64);

    struct Unpublished {
        bytes: Vec<u8>,
        head: Head,
    }

    fn head(index: &Connection) -> rusqlite::Result<Head> {
        index.query_row("SELECT current,previous,generation FROM heads WHERE kind='config-home-games' AND key='global'", [], |r| {
            r.try_into()
        })
    }

    fn receipts(index: &Connection) -> Result<i64> {
        let count = index.query_row("SELECT count(*) FROM receipts", [], |row| row.get(0));
        Ok(count.context("统计索引的全部业务凭据")?)
    }

    impl Unpublished {
        fn capture(h: &Home, index: &Connection) -> Result<Self> {
            Ok(Self { bytes: read_fixture(h.conf())?, head: head(index)? })
        }

        fn verify(&self, h: &Home, index: &Connection) -> Result {
            // 活动文件和索引处在两个边界；仅保留内容不足以证明事务完整回滚。
            assert_eq!(read_fixture(h.conf())?, self.bytes);
            assert_eq!(head(index)?, self.head);
            assert_eq!(receipts(index)?, 0, "不得留下任何部分回执");
            Ok(())
        }
    }

    struct ReceiptObject {
        digest: String,
        bytes: Vec<u8>,
    }

    impl ReceiptObject {
        fn path(&self, h: &Home) -> std::path::PathBuf {
            h.metadata().join("objects").join(&self.digest)
        }
    }

    fn fail_receipt_commit(h: &Home) -> Result<Unpublished> {
        let index = Connection::open_with_flags(h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let original = Unpublished::capture(h, &index)?;
        // INSERT 已执行；仅延迟外键在 SQLite COMMIT 时才拒绝这笔回执。
        index.execute_batch(
            "CREATE TABLE fixture_receipt_parent(id INTEGER PRIMARY KEY);
             CREATE TABLE fixture_receipt_child(id INTEGER REFERENCES fixture_receipt_parent(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER fixture_refuse_receipt_commit AFTER INSERT ON receipts
             WHEN NEW.kind='config-home-games' AND NEW.key='global'
             BEGIN INSERT INTO fixture_receipt_child VALUES(1); END;",
        )?;
        assert_delayed_fk_failure(h)?;
        original.verify(h, &index)?;
        index.execute_batch(
            "DROP TRIGGER fixture_refuse_receipt_commit; DROP TABLE fixture_receipt_child; DROP TABLE fixture_receipt_parent;",
        )?;
        Ok(original)
    }

    fn assert_delayed_fk_failure(h: &Home) -> Result {
        // 不继承桌面日志环境，直接断言 SQLite 原始故障，不把业务拒绝混为约束冲突。
        let failed = h.command().args(SECOND).env_remove("SSMT4_NATIVE_LOG_PIPE").env_remove("SSMT4_OPERATION_ID").output()?;
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(!failed.status.success() && stderr.contains("FOREIGN KEY constraint failed"), "{stderr}");
        assert!(failed.stdout.is_empty(), "回执没有提交，不应返回保存成功");
        Ok(())
    }

    // 从真正成功的保存取得规范文件名和字节，不复制生产序列化或暂存协议。
    fn second_object() -> Result<ReceiptObject> {
        let donor = initialized()?;
        donor.json(SECOND)?;
        let digest = head(&donor.index()?)?.0;
        let bytes = read_fixture(donor.metadata().join("objects").join(&digest))?;
        Ok(ReceiptObject { digest, bytes })
    }

    fn reject_collision(h: &Home, object: &ReceiptObject) -> Result {
        let index = h.index()?;
        let original = Unpublished::capture(h, &index)?;
        let path = object.path(h);
        let inode = fs::symlink_metadata(&path)?.ino();
        let assert_foreign = || -> Result {
            // 内容命中不能替代已登记身份；用同一物证复核拒绝与后续成功写入。
            assert_eq!(fs::symlink_metadata(&path)?.ino(), inode);
            assert_eq!(read_fixture(&path)?, object.bytes);
            let claimed: bool = index
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM objects WHERE digest=?1 AND ino=?2)",
                    (&object.digest, i64::from_ne_bytes(inode.to_ne_bytes())),
                    |r| r.get(0),
                )
                .context("检查碰撞对象是否被错误登记")?;
            assert!(!claimed, "不能登记同内容的外来 inode");
            Ok(())
        };
        h.reject(SECOND)?;
        original.verify(h, &index)?;
        assert_foreign()?;

        // 别的内容不受碰撞阻塞，也不能顺手接管或清理这个文件。
        assert_eq!(h.json(THIRD)?["selected"], "third");
        let saved = head(&index)?;
        assert_ne!(saved.0, object.digest);
        assert_eq!((saved.1, saved.2), (Some(original.head.0), original.head.2 + 1));
        assert_eq!(receipts(&index)?, 0);
        assert_foreign()?;
        Ok(())
    }

    #[test]
    fn receipt_object_commit_rollback_allows_same_value_once_after_restart() -> Result {
        let h = initialized()?;
        let index = h.index()?;
        let rollback = fail_receipt_commit(&h)?;
        // 新进程不能把回滚遗留的对象误认成已提交的业务文件。
        h.ok(&[], None)?;
        rollback.verify(&h, &index)?;
        retry_saved_value(&h, &index, rollback.head)
    }

    fn retry_saved_value(h: &Home, index: &Connection, original: Head) -> Result {
        assert_eq!(h.json(SECOND)?["selected"], "second");
        let saved = head(index)?;
        assert_ne!(saved.0, original.0);
        assert_eq!(saved.1, Some(original.0));
        assert_eq!(saved.2, original.2 + 1);
        assert_eq!(receipts(index)?, 0);
        let after = selected_on_disk(h, "second")?;

        // 第二次保存相同值必须复用首次成功提交，不再推进代次。
        assert_eq!(h.json(SECOND)?["selected"], "second");
        assert_eq!(head(index)?, saved);
        assert_eq!(receipts(index)?, 0);
        assert_eq!(fs::read_to_string(h.conf())?, after);
        assert_eq!(home_games(&h.check()?)["state"], "consistent");
        Ok(())
    }

    #[test]
    fn receipt_object_commit_rollback_rejects_same_bytes_on_a_replacement_inode() -> Result {
        let h = initialized()?;
        let object = second_object()?;
        fail_receipt_commit(&h)?;
        let path = object.path(&h);
        let held = h.0.path().join("held-receipt-object");
        // 原对象先保留在同卷，避免文件系统重用旧 inode 后掩盖换件。
        crate::move_fixture(&path, &held)?;
        let original_inode = fs::metadata(&held)?.ino();
        assert_eq!(read_fixture(&held)?, object.bytes);
        fs::copy(&held, &path)?;
        assert_ne!(fs::metadata(&path)?.ino(), original_inode);

        reject_collision(&h, &object)?;
        assert_eq!(fs::metadata(&held)?.ino(), original_inode);
        assert_eq!(read_fixture(held)?, object.bytes);
        Ok(())
    }

    #[test]
    fn receipt_object_prepare_rejects_preexisting_unregistered_same_name() -> Result {
        let h = initialized()?;
        let object = second_object()?;
        let path = object.path(&h);
        assert!(!path.exists());
        // 在首次 prepare 前按正式文件名写入，区分从未登记与登记后换件。
        write_fixture(&path, &object.bytes)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        reject_collision(&h, &object)
    }
}
