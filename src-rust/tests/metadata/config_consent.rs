//! 普通编辑、同名换件与重启都经过真实助手；仅在临时 HOME 模拟旧版待办。
use super::{Home, Result, Value, business_db::close_fixture, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

// apply 在独立助手进程内执行；status 只读取已发布报告，不触发复查。
const APPLY: &[&str] = &["ui-metadata", "apply"];
const STATUS: &[&str] = &["ui-metadata", "status"];

#[derive(Clone, Copy)]
enum Scope {
    HomeGames,
    Game,
}

impl Scope {
    fn edit_unprotected(self, text: &str) -> String {
        // 主题属于普通偏好；游戏配置里的令牌只能保留活动文件中的值。
        match self {
            Self::HomeGames => edit(text, "theme", ("dark", "light")),
            Self::Game => edit(text, "api_token", ("fixture-old", "fixture-later")),
        }
    }
}

// 两种文件共享协议，但首页是固定全局键，游戏配置则按游戏键寻址。
const SCOPES: [Scope; 2] = [Scope::HomeGames, Scope::Game];

struct Config {
    home: Home,
    path: PathBuf,
    kind: &'static str,
    key: &'static str,
    protected: &'static str,
}

impl Config {
    fn new(scope: Scope) -> Result<Self> {
        let home = Home::new()?;
        // 通过正常写者或首次启动建立可信点，不直接在 SQLite 中写受信数据。
        let (path, kind, key, protected) = match scope {
            Scope::HomeGames => {
                home.ok(&[], None)?;
                home.json(&["ui-preferences", "theme", "dark"])?;
                home.json(&["ui-preferences", "home-games", "select", "trusted"])?;
                // 让外部编辑只变更选中项，不改已登记的游戏顺序。
                for id in ["outside", "later"] {
                    home.json(&["ui-preferences", "home-games", "add", id])?;
                }
                (home.conf(), "config-home-games", "global", "home_game_selected")
            }
            Scope::Game => {
                // 旧游戏配置没有对应公开写者，由正常启动确认现有文件。
                home.bind_roots()?;
                let games = home.root().join("config/games");
                fs::create_dir_all(&games)?;
                let path = games.join("consent.conf");
                write_fixture(&path, "version=2\ngame_id=consent\napi_token=fixture-old\nquality=trusted\n")?;
                home.ok(&[], None)?;
                (path, "config-game", "consent", "quality")
            }
        };
        // 必须先确认夹具完整，否则后面的拒绝可能来自初始化而非并发编辑。
        let config = Self { home, path, kind, key, protected };
        assert_eq!(config.item(&config.home.check()?)?["state"], "consistent");
        Ok(config)
    }

    fn item<'a>(&self, report: &'a Value) -> Result<&'a Value> {
        // 首页可能同时报告 .bak；选择必须基于活动文件对应的可信头。
        Ok(report["items"]
            .as_array()
            .context("恢复报告缺少条目")?
            .iter()
            .find(|r| r["kind"] == self.kind && r["key"] == self.key && r["source"] == "trusted")
            .with_context(|| format!("缺少可信的 {}/{}: {report}", self.kind, self.key))?)
    }

    fn confirm_restore(&self, state: &str) -> Result {
        let report = self.home.check()?;
        let item = self.item(&report)?;
        // 每次重新确认都必须以新报告实际读到的现场状态为准。
        assert_eq!(item["state"], state, "{item}");
        self.home.choose_item(&report, item, "restore")
    }

    fn with_outside_edit(scope: Scope) -> Result<(Self, String, String)> {
        let config = Self::new(scope)?;
        let trusted = fs::read_to_string(&config.path)?;
        let outside = edit(&trusted, config.protected, ("trusted", "outside"));
        write_fixture(&config.path, &outside)?;
        config.confirm_restore("changed")?;
        Ok((config, trusted, outside))
    }

    fn reject_apply(&self, live: &str) -> Result {
        // 先记下本次现场和可信头，以排除失败前已部分发布。
        let original = identity(&self.path)?;
        let head = self.home.current_digest(self.kind, self.key)?.context("拒绝测试缺少可信头")?;
        let output = self.home.run(APPLY, None)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        // 异常退出、其他故障与伪造的成功回执均不算授权拒绝。
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("报告已过期"), "{stderr}");
        assert!(output.stdout.is_empty(), "失败的恢复不能打印成功回执");
        assert_eq!(identity(&self.path)?, original);
        assert_eq!(read_fixture(&self.path)?, live.as_bytes());
        assert_eq!(self.home.current_digest(self.kind, self.key)?.as_deref(), Some(head.as_str()));
        assert_eq!(self.home.json(STATUS)?["pending"], true);
        Ok(())
    }

    // 弃掉拒绝的确认，不能借下一次应用悄悄改用较新的现场。
    fn cancel(&self) -> Result {
        assert_eq!(self.home.json(&["ui-metadata", "cancel"])?["pending"], false);
        Ok(())
    }

    fn reject_and_cancel(&self, live: &str) -> Result {
        self.reject_apply(live)?;
        self.cancel()
    }

    fn reconfirm_and_restore(&self, trusted: &str, live: &str) -> Result {
        self.confirm_restore("changed")?;
        self.assert_restored(&self.home.json(APPLY)?, trusted, live)
    }

    fn assert_restored(&self, report: &Value, expected: &str, original: &str) -> Result {
        // 除了原件留存，还要从真实报告核对本次方向已完成而非依然等待。
        assert_eq!(report["pending"], false, "恢复必须结算，而非只改文件");
        assert_eq!(self.item(report)?["state"], "consistent");
        assert_eq!(read_fixture(&self.path)?, expected.as_bytes());
        // 原件必须是发布前的实际现场，不能用 check 时的旧字节替代。
        let dir = self.path.parent().context("配置文件缺少父目录")?;
        let name = self.path.file_name().context("配置文件缺少文件名")?;
        let mut kept = 0;
        for entry in fs::read_dir(dir)? {
            // 暂存可能包含多个文件；只把实际归档的配置原件计入。
            let entry = entry?;
            if entry.file_name().as_encoded_bytes().starts_with(b".ssmt4-recovery-") {
                assert_eq!(read_fixture(entry.path().join(name))?, original.as_bytes());
                kept += 1;
            }
        }
        assert_eq!(kept, 1, "应只保全真正发布时的原件");
        Ok(())
    }
}

#[test]
fn cancelled_check_keeps_last_report_and_observed_files() -> Result {
    // 使用游戏配置保证变更属于可恢复投影，而不是被忽略的普通偏好。
    let config = Config::new(Scope::Game)?;
    let previous = config.home.check()?;
    let before = config.home.head_versions(config.kind, config.key)?;
    let changed = "version=2\ngame_id=consent\napi_token=fixture-old\nquality=outside\n";
    write_fixture(&config.path, changed)?;
    // 第一域之前、下一域开始前、所有域已读完但尚未发布，分别关闭许可管道。
    for stop in [0, 2, usize::MAX] {
        cancel_interactive_check(&config.home, stop)?;
        // 被中止的读数既不能替换上一份报告，也不能更新索引或活动文件。
        let saved = config.home.json(STATUS)?;
        assert_eq!(saved["reportId"], previous["reportId"]);
        assert_eq!(config.item(&saved)?["state"], "consistent");
        assert_eq!(saved["pending"], false);
        assert_eq!(config.home.head_versions(config.kind, config.key)?, before);
        assert_eq!(read_fixture(&config.path)?, changed.as_bytes());
    }
    assert_eq!(config.item(&config.home.check()?)?["state"], "changed");
    Ok(())
}

fn cancel_interactive_check(home: &Home, stop: usize) -> Result {
    use std::{
        io::{Read, Write},
        process::Stdio,
    };
    let mut child = home.command().args(["ui-metadata", "check-interactive"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut output = child.stdout.take().context("检查缺少输出管道")?;
    let mut input = child.stdin.take().context("检查缺少许可管道")?;
    let mut marker = [0];
    let mut n = 0;
    // 读取宿主的阶段标志后才授权下一段，不依赖进程调度或时间间隔。
    loop {
        output.read_exact(&mut marker)?;
        assert!(matches!(marker[0], b'.' | b'?'));
        if n == stop || marker == *b"?" {
            break;
        }
        input.write_all(b"1")?;
        n += 1;
    }
    // EOF 表示用户撤销许可；助手仍须正常退出并返回明确的取消回执。
    drop(input);
    let reply: Value = serde_json::from_reader(output)?;
    assert!(child.wait()?.success());
    assert_eq!(reply, serde_json::json!({"cancelled":true}));
    Ok(())
}

#[test]
#[ignore = "手动在参考文件系统上度量：不把本地单项耗时作为生产 RTO 保证"]
fn measure_home_setting_recovery() -> Result {
    for _ in 0..5 {
        measure_once()?;
    }
    Ok(())
}

fn measure_once() -> Result {
    use std::time::Instant;

    // 每次测量重新生成可信头及外部差异；耗时包含发布与实际读回。
    let config = Config::new(Scope::HomeGames)?;
    let trusted = fs::read_to_string(&config.path)?;
    let changed = edit(&trusted, config.protected, ("trusted", "outside"));
    write_fixture(&config.path, &changed)?;
    let start = Instant::now();
    let report = config.home.check()?;
    let checked = start.elapsed();
    let item = config.item(&report)?;
    assert_eq!(item["state"], "changed");
    config.home.choose_item(&report, item, "restore")?;
    let result = config.home.json(APPLY)?;
    config.assert_restored(&result, &trusted, &changed)?;
    assert_eq!(config.home.json(&["ui-preferences", "home-games"])?["selected"], "trusted");
    println!("config_bytes={} check_ms={} through_readback_ms={}", trusted.len(), checked.as_millis(), start.elapsed().as_millis());
    Ok(())
}

// 单看字节或文件名不能发现同名换件；同时记录卷和 inode。
fn identity(path: &Path) -> Result<(u64, u64)> {
    let stat = fs::metadata(path)?;
    Ok((stat.dev(), stat.ino()))
}

fn edit(text: &str, field: &str, (before, after): (&str, &str)) -> String {
    // 只允许修改夹具所声明的一个字段，避免测试因为替换未发生而假通过。
    let old = format!("{field}={before}\n");
    assert_eq!(text.matches(&old).count(), 1, "没有唯一的测试字段 {field}={before}");
    text.replace(&old, &format!("{field}={after}\n"))
}

#[test]
fn repeated_confirmation_keeps_one_original_one_publication_and_one_settlement() -> Result {
    for scope in SCOPES {
        let config = Config::new(scope)?;
        let home = &config.home;
        let trusted = fs::read_to_string(&config.path)?;
        let outside = edit(&trusted, config.protected, ("trusted", "outside"));
        write_fixture(&config.path, &outside)?;
        let original = identity(&config.path)?;
        let versions = home.head_versions(config.kind, config.key)?;
        let report = home.check()?;
        let item = config.item(&report)?;
        assert_eq!(item["state"], "changed");
        // 重试必须原样重发首次确认，不能用新的报告重建选择。
        let request = serde_json::json!({"reportId":report["reportId"],"items":[{"id":item["id"],"action":"restore"}]});
        home.ok(&["ui-metadata", "plan"], Some(&request))?;
        let queued = home.json(STATUS)?;
        assert_eq!(queued["planProgress"]["phase"], "queued");
        home.repeat_selection(&request, &queued["planProgress"])?;
        assert_eq!(read_fixture(&config.path)?, outside.as_bytes());
        assert_eq!(identity(&config.path)?, original);
        assert_eq!(home.head_versions(config.kind, config.key)?, versions);

        // 第一次应用发布新 inode；后续重放不能换 inode、保全第二份原件或推进头。
        let settled = home.json(APPLY)?;
        config.assert_restored(&settled, &trusted, &outside)?;
        let published = identity(&config.path)?;
        let head = home.head_versions(config.kind, config.key)?;
        assert_ne!(original, published);
        assert_eq!(settled["planProgress"]["phase"], "settled");
        home.repeat_selection(&request, &settled["planProgress"])?;
        let retry = home.json(APPLY)?;
        assert_eq!(retry["planProgress"], settled["planProgress"]);
        assert_eq!(identity(&config.path)?, published);
        assert_eq!(home.head_versions(config.kind, config.key)?, head);
        config.assert_restored(&retry, &trusted, &outside)?;
    }
    Ok(())
}

#[test]
fn same_inode_unrelated_edits_merge_and_preserve_latest_original() -> Result {
    for scope in SCOPES {
        let (config, trusted, outside) = Config::with_outside_edit(scope)?;
        let original = identity(&config.path)?;
        let initial = fs::metadata(&config.path)?;
        // 普通原位保存只改投影外的主题或既有私有字段。
        let live = scope.edit_unprotected(&outside);
        write_fixture(&config.path, &live)?;
        assert_eq!(identity(&config.path)?, original);
        let edited = fs::metadata(&config.path)?;
        // 无创建时间时以 ctime 见证身份；若普通编辑使见证变化就需要重签。
        if edited.created().is_err() && (initial.ctime(), initial.ctime_nsec()) != (edited.ctime(), edited.ctime_nsec()) {
            config.reject_and_cancel(&live)?;
            config.confirm_restore("changed")?;
        }
        let expected = scope.edit_unprotected(&trusted);
        config.assert_restored(&config.home.json(APPLY)?, &expected, &live)?;
    }
    Ok(())
}

#[test]
fn same_inode_protected_field_change_requires_new_confirmation() -> Result {
    for scope in SCOPES {
        let (config, trusted, outside) = Config::with_outside_edit(scope)?;
        let original = identity(&config.path)?;
        let later = edit(&outside, config.protected, ("outside", "later"));
        write_fixture(&config.path, &later)?;
        assert_eq!(identity(&config.path)?, original);
        // 同 inode 的新受保护值仍是第三值，不能沿用旧方向。
        config.reject_and_cancel(&later)?;
        config.reconfirm_and_restore(&trusted, &later)?;
    }
    Ok(())
}

#[test]
fn byte_identical_replacement_requires_new_confirmation() -> Result {
    for scope in SCOPES {
        let (config, trusted, outside) = Config::with_outside_edit(scope)?;
        let held = config.home.0.path().join("confirmed-original.conf");
        // 保留已确认 inode，令普通另存替换不受 inode 复用影响。
        move_fixture(&config.path, &held)?;
        fs::copy(&held, &config.path)?;
        assert_ne!(identity(&config.path)?, identity(&held)?);
        assert_eq!(read_fixture(&config.path)?, read_fixture(&held)?);
        config.reject_and_cancel(&outside)?;
        config.reconfirm_and_restore(&trusted, &outside)?;
    }
    Ok(())
}

#[test]
fn witnessless_legacy_plan_rejects_on_apply_and_restart_then_can_be_reselected() -> Result {
    for scope in SCOPES {
        let (config, trusted, outside) = Config::with_outside_edit(scope)?;
        let index = Connection::open_with_flags(config.home.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        // 保留真实计划的选择、代次和前态，仅抹去旧版宿主没有登记的见证。
        let sql = "UPDATE steps SET source=json_set(source,'$.witness',NULL)
                   WHERE kind=?1 AND key=?2 AND action='restore' AND done=0 AND json_type(source,'$.witness')='text'";
        let legacy = index.execute(sql, (config.kind, config.key)).context("清除测试步骤的配置见证")?;
        assert_eq!(legacy, 1, "必须恰好模拟一个旧计划条目");
        close_fixture(index)?;
        config.reject_apply(&outside)?;
        let original = identity(&config.path)?;
        // 普通重启可返回成功，但必须报告计划失败，不能冒充业务恢复成功。
        config.home.ok(&[], None)?;
        let status = config.home.json(STATUS)?;
        assert_eq!(status["pending"], true);
        assert!(status["items"].as_array().context("重启报告缺少条目")?.iter().any(|r| r["kind"] == "recovery-plan"));
        assert_eq!(identity(&config.path)?, original);
        assert_eq!(read_fixture(&config.path)?, outside.as_bytes());
        // 重启失败后的原计划仍待处理；显式取消后才能用新见证确认。
        config.cancel()?;
        config.confirm_restore("changed")?;
        config.home.ok(&[], None)?;
        config.assert_restored(&config.home.json(STATUS)?, &trusted, &outside)?;
    }
    Ok(())
}

#[test]
fn confirming_a_missing_file_never_allows_overwriting_a_new_file() -> Result {
    for scope in SCOPES {
        let config = Config::new(scope)?;
        fs::remove_file(&config.path)?;
        // 缺失报告不能授权以后出现的文件，即使所保护的投影为空。
        config.confirm_restore("missing")?;
        let appeared = match scope {
            // 仅新增主题：首页投影不是区分文件缺失与出现的依据。
            Scope::HomeGames => "version=2\ntheme=light\n",
            Scope::Game => "version=2\ngame_id=consent\napi_token=fixture-later\nquality=later\n",
        };
        write_fixture(&config.path, appeared)?;
        config.reject_and_cancel(appeared)?;
    }
    Ok(())
}

#[test]
fn restart_uses_the_registered_original_and_candidate_not_just_the_target_value() -> Result {
    for boundary in ["held", "published", "foreign"] {
        let (config, trusted, outside) = Config::with_outside_edit(Scope::HomeGames)?;
        let index = Connection::open_with_flags(config.home.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        // 只阻止登记完成，不阻止配置本身先发布及实际原件保全。
        index.execute_batch("CREATE TRIGGER pause_done BEFORE UPDATE OF done ON steps BEGIN SELECT RAISE(ABORT,'fixture'); END")?;
        config.home.reject(APPLY)?;
        let (token, done): (String, i64) = index.query_row(
            "SELECT json_extract(source,'$.config_stage.token'),done FROM steps WHERE kind='config-home-games'",
            [],
            |r| r.try_into(),
        )?;
        assert_eq!(done, 0);
        assert_eq!(read_fixture(&config.path)?, trusted.as_bytes());
        let archive = config.path.parent().unwrap().join(format!(".ssmt4-recovery-{token}"));
        assert_eq!(read_fixture(archive.join("global.conf"))?, outside.as_bytes());
        // 在同卷上还原已保全、候选尚未改名的持久状态；不使用延时或生产故障钩子。
        match boundary {
            "held" => move_fixture(&config.path, archive.join("candidate"))?,
            "foreign" => {
                // 同字节外来 inode 不属于这笔准备好的提交。
                move_fixture(&config.path, config.home.0.path().join("detached.conf"))?;
                write_fixture(&config.path, &trusted)?;
            }
            _ => {}
        }
        // 先解除故障并关闭夹具连接，随后由新进程读取持久阶段。
        index.execute_batch("DROP TRIGGER pause_done")?;
        close_fixture(index)?;
        config.home.ok(&[], None)?;
        let status = config.home.json(STATUS)?;
        if boundary == "foreign" {
            assert_eq!(status["pending"], true, "业务值相同不能证明是本步骤发布的文件");
            assert_eq!(read_fixture(&config.path)?, trusted.as_bytes());
            assert_eq!(read_fixture(archive.join("global.conf"))?, outside.as_bytes());
        } else {
            config.assert_restored(&status, &trusted, &outside)?;
        }
    }
    Ok(())
}
