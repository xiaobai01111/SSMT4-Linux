//! 在隔离助手的文件同步与目录同步两处注入故障，分别核对原件、回执和可信头。
use super::{Home, Result, Value, json, read_fixture, write_fixture};
use std::{fs, path::Path, process::Command};

const OPERATION: &str = "c07649cc-e29c-40ab-95d9-163b56cc73b2";
const PRIVATE: &str = "fixture-private-api-key";
const OLD_GAME: &str = "fixture-private-first-game";
const NEW_GAME: &str = "fixture-private-next-game";

#[test]
fn config_publication_faults_distinguish_old_and_new_bytes() -> Result {
    let fixture = tempfile::tempdir()?;
    let shim = fixture.path().join("config-fault.so");
    compile_config_fault(&shim)?;

    // 普通全局偏好不推进可信头；首页写入须在两阶段都保持自己的登记顺序。
    for phase in ["before", "after", "before-ro", "after-ro"] {
        config_fault(&shim, phase, &["theme", "light"])?;
        config_fault(&shim, phase, &["home-games", "select", NEW_GAME])?;
    }
    Ok(())
}

pub(super) fn compile_config_fault(shim: &Path) -> Result {
    // 与导出用例共用真实同步故障探针；不改全局加载器或当前进程。
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src-rust/tests/fixtures/support/config_fault.c");
    let built = Command::new("cc").args(["-shared", "-fPIC", "-O2", "-o"]).arg(shim).arg(source).output()?;
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    Ok(())
}

fn config_fault(shim: &Path, phase: &str, request: &[&str]) -> Result {
    let home = Home::new()?;
    let entry = home.conf();
    home.bind_roots()?;
    write_fixture(&entry, format!("version=2\nfixture_api_key={PRIVATE}\ntheme=dark\n"))?;
    home.ok(&[], None)?;
    // 用实际提交建立可信头，接下来的故障只能阻止或延后它的推进。
    home.json(&["ui-preferences", "home-games", "select", OLD_GAME])?;
    let head = || -> Result<(i64, String)> {
        let sql = "SELECT generation,current FROM heads WHERE kind='config-home-games' AND key='global'";
        let entry = home.index()?.query_row(sql, [], |row| row.try_into())?;
        Ok(entry)
    };
    let original_head = head()?;
    let original = fs::read_to_string(&entry)?;
    // 按用户提交的字段构造精确期望，确保非相关字段和凭据原样保留。
    let (old, new) = if request[0] == "theme" {
        ("theme=dark\n".into(), "theme=light\n".into())
    } else {
        (
            format!("home_game_ids={OLD_GAME}\nhome_game_selected={OLD_GAME}\n"),
            format!("home_game_ids={OLD_GAME} {NEW_GAME}\nhome_game_selected={NEW_GAME}\n"),
        )
    };
    assert!(original.contains(&old), "missing seeded config fields");

    // 故障仅注入此次真正的助手，并按目标与同步阶段过滤。
    let failed = home
        .command()
        .arg("ui-preferences")
        .args(request)
        .env("SSMT4_NATIVE_LOG_PIPE", "1")
        .env("SSMT4_OPERATION_ID", OPERATION)
        .env("LC_ALL", "C")
        .env("LD_PRELOAD", shim)
        .env("SSMT4_TEST_CONFIG_FAULT_HELPER", &home.1)
        .env("SSMT4_TEST_CONFIG_FAULT_TARGET", entry.canonicalize()?)
        .env("SSMT4_TEST_CONFIG_FAULT_PHASE", phase)
        .output()?;
    let stderr = String::from_utf8(failed.stderr)?;
    assert!(!failed.status.success(), "{phase} {request:?}: {stderr}");
    assert!(failed.stdout.is_empty(), "a failed save must not print a success snapshot");
    let business = failed_config_frames(&home, &stderr);
    let expected = expected_config((phase, &business, &stderr), original, (&old, &new));
    assert_eq!(read_fixture(&entry)?, expected.as_bytes(), "{phase} {request:?}");
    // 直接读索引；重新走启动流程可能已消费这次待确认的凭据。
    assert_eq!(head()?, original_head, "{phase} {request:?} must not advance recovery");
    if phase == "before-ro" {
        // 预检查过后才出现只读错误，解除故障可用相同值继续未结的保存。
        let command: Vec<_> = std::iter::once("ui-preferences").chain(request.iter().copied()).collect();
        home.json(&command)?;
        assert_eq!(fs::read_to_string(&entry)?, expected.replace(&old, &new));
        assert_eq!(head()?.0, original_head.0 + i64::from(request[0] == "home-games"));
    }
    Ok(())
}

fn failed_config_frames(home: &Home, stderr: &str) -> Vec<Value> {
    // 原生回执不能把业务内容、凭据或私有目录泄漏给诊断日志。
    for private in [PRIVATE, OLD_GAME, NEW_GAME, home.0.path().to_str().unwrap()] {
        assert!(!stderr.contains(private), "native response leaked fixture data");
    }
    // 非业务 stderr 行不是结构化回执的一部分。
    stderr.lines().filter_map(|line| serde_json::from_str(line).ok()).filter(|frame: &Value| frame["kind"] == "businessError").collect()
}

fn expected_config((phase, business, stderr): (&str, &[Value], &str), original: String, (old, new): (&str, &str)) -> String {
    // 只有发布后目录同步失败会留下新正文；读回尚未构成可信凭据。
    if phase.starts_with("after") {
        assert_eq!(
            business,
            [json!({"kind":"businessError", "operationId":OPERATION, "errorCode":"CONFIG_PUBLISHED_UNSYNCED"})],
            "{stderr}"
        );
        return original.replace(old, new);
    }
    // 发布前的 EROFS 与普通 I/O 错误由不同入口处理，但都保留旧字节。
    if phase == "before-ro" {
        assert_eq!(business, [json!({"kind":"businessError", "operationId":OPERATION, "errorCode":"CONFIG_READ_ONLY"})], "{stderr}");
    } else {
        assert!(business.is_empty(), "other pre-publish I/O failures are ordinary: {stderr}");
        assert!(stderr.contains("os error 5"), "expected injected I/O failure: {stderr}");
    }
    original
}

mod object_publication {
    use super::{Home, NEW_GAME, OLD_GAME, PRIVATE, Result, json, read_fixture, write_fixture};
    use crate::home_games;
    use std::{fs, process::Command};

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures");

    #[test]
    fn interrupted_object_publication_can_retry_same_value() -> Result {
        for boundary in ["renameat2", "fsync"] {
            // 中途杀死的助手与下一次正式入口共享同一隔离的 HOME。
            let home = Home::new()?;
            let config = home.conf();
            home.bind_roots()?;
            write_fixture(&config, format!("version=2\nfixture_api_key={PRIVATE}\ntheme=dark\n"))?;
            home.ok(&[], None)?;
            home.json(&["ui-preferences", "home-games", "select", OLD_GAME])?;

            // 不通过正式入口读状态：启动可能已经结算待确认的凭据。
            let state = || -> Result<(i64, String, Option<String>, i64)> {
                let sql = "SELECT generation,current,previous,(SELECT count(*) FROM receipts)
                           FROM heads WHERE kind='config-home-games' AND key='global'";
                Ok(home.index()?.query_row(sql, [], |row| row.try_into())?)
            };
            let original = state()?;
            // 初始状态无未结回执；记录原文件和摘要正文以区分泄漏与发布。
            assert_eq!(original.3, 0, "{boundary}");
            let original_config = fs::read_to_string(&config)?;
            let objects = home.metadata().join("objects").canonicalize()?;
            let previous = objects.join(&original.1);
            let original_object = read_fixture(&previous)?;
            let request = ["ui-preferences", "home-games", "select", NEW_GAME];
            let cut = Command::new("python3")
                .args(["-E", "-s", "-B", FIXTURES, "support.metadata_publication", boundary])
                .arg(&objects)
                .arg(&home.1)
                .args(request)
                .env_remove("SSMT4_WORKTREE_RESOURCES")
                .env("HOME", home.0.path())
                .env("XDG_CONFIG_HOME", home.0.path().join("xdg"))
                .current_dir(home.0.path())
                .output()?;
            assert!(cut.status.success(), "{boundary}: {}", String::from_utf8_lossy(&cut.stderr));
            let digest = std::str::from_utf8(&cut.stdout)?.trim();
            // 文件同步完成却被杀时对象可能已现身，但尚未得到应用层授权。
            assert_eq!(objects.join(digest).is_file(), boundary == "fsync", "{boundary}");
            assert_eq!(fs::read_to_string(&config)?, original_config, "{boundary}");
            assert_eq!(read_fixture(&previous)?, original_object, "{boundary}");
            assert_eq!(state()?, original, "{boundary}");

            // 崩溃恢复不主动采信游离对象；重新进行相同的显式保存才发布。
            home.ok(&[], None)?;
            assert_eq!(fs::read_to_string(&config)?, original_config, "{boundary}");
            assert_eq!(state()?, original, "{boundary}");

            assert_eq!(home.json(&request)?, json!({"ids":[OLD_GAME, NEW_GAME], "selected":NEW_GAME}), "{boundary}");
            let old_fields = format!("home_game_ids={OLD_GAME}\nhome_game_selected={OLD_GAME}\n");
            let new_fields = format!("home_game_ids={OLD_GAME} {NEW_GAME}\nhome_game_selected={NEW_GAME}\n");
            assert!(original_config.contains(&old_fields), "{boundary}");
            assert_eq!(fs::read_to_string(&config)?, original_config.replace(&old_fields, &new_fields), "{boundary}");
            // 重试只能增加一次世代，且原对象原样保留为上一份。
            assert_eq!(state()?, (original.0 + 1, digest.to_owned(), Some(original.1), 0), "{boundary}");
            assert_eq!(read_fixture(previous)?, original_object, "{boundary}");
            assert_eq!(home_games(&home.check()?)["state"], "consistent", "{boundary}");
        }
        Ok(())
    }
}
