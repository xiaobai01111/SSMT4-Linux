//! 在临时 HOME 使用真实调度器和测试 CA，不修改系统信任根。
//! 回执检查同时覆盖 SQLite 历史与任务日志；最终文件始终独立于游戏目录。
//! 回环夹具会逐项记录请求方法，用来判断是否真的重取固定入口。

use super::*;
use crate::server::proton::jobs::Control;
use crate::server::{
    cache_management::in_test_home,
    download::{Integrity, Phase, http_fixture::Fixture},
};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

mod socket;

const SIZE: u64 = 65537;
// 参考摘要对应 HTTP 夹具默认正文，和业务下载器的计算互相独立。
const RELEASE: &str = "test-game:91:186ecbca9e96dd4161bddd2a1b83578f69841c33036c83244c72e9d7ee1fd058";
const FILENAME: &str = "OfficialSetup.exe";

fn artifact(url: String, size: u64) -> LauncherInstaller {
    LauncherInstaller { url, filename: FILENAME.into(), size, sha256: RELEASE.rsplit(':').next().unwrap().into() }
}

fn expected() -> [u8; 32] {
    let bytes = (0..SIZE).map(|offset| ((offset * 31 + 7) % 251) as u8).collect::<Vec<_>>();
    Sha256::digest(&bytes).into()
}

// 夹具和重启使用同一真实传输日志；上游 CA 仅交给当次下载管理器。
fn manager(store: &Store, fixture: &Fixture) -> io::Result<DownloadManager> {
    let ca = fs::read(fixture.path("ca.pem"))?;
    DownloadManager::with_test_ca_at(&store.root, &ca).map_err(io::Error::other)
}

fn media(url: String, size: u64, digest: [u8; 32]) -> Artifact {
    Artifact { installer: artifact(url, size), release: RELEASE.into(), digest }
}

fn wait(manager: &DownloadManager, id: i64) -> io::Result<TaskSnapshot> {
    manager.wait(TaskId(id)).map_err(io::Error::other)
}

// 放行正文后只等待原生完成，不触发公共历史结算。
fn release_and_wait(manager: &DownloadManager, id: i64, barrier: PathBuf) -> io::Result<TaskSnapshot> {
    let released = fs::write(barrier, []);
    released?;
    wait(manager, id)
}

fn destination(dirs: &UserDirs, id: i64) -> PathBuf {
    // 真正的测试目录随临时 HOME 一起清理，不访问玩家下载目录。
    dirs.data_dir().join(DIRECTORY).join(id.to_string()).join(FILENAME)
}

#[test]
fn launcher_installer_refreshes_expired_redirect_and_preserves_verified_history() -> io::Result<()> {
    let name = concat!(module_path!(), "::launcher_installer_refreshes_expired_redirect_and_preserves_verified_history");
    in_test_home(name.trim_start_matches("ssmt4_linux::"), || {
        let fixture = Fixture::new(
            r#"{
            "/start":[{"status":302,"headers":[["Location","/expired?auth_key=transient-expired"]]},
                      {"status":302,"headers":[["Location","/file?auth_key=transient-fresh"]],"repeat":true}],
            "/expired":[{"status":403,"repeat":true}],
            "/file":[{"gate_body":[0,"body"],"repeat":true}]
        }"#,
        )?;
        let mut store = Store::for_user()?;
        let manager = manager(&store, &fixture)?;
        let dirs = UserDirs::current()?;
        let proof = expected();
        let source = media(fixture.url(1, "/start?channel=public"), SIZE, proof);
        let row = store.submit_launcher(&manager, &dirs, source)?;
        let id = row.job_id;
        assert_ne!(id, 91);
        assert_active_record(&mut store, id)?;
        // 先核对活动记录再放行正文，避免快速传输在入队应答前结算。
        let task = release_and_wait(&manager, id, fixture.path("body.release"))?;
        assert_eq!(task.integrity, Some(Integrity::Verified));
        assert_eq!(task.phase, Phase::Completed);
        manager.shutdown().map_err(io::Error::other)?;
        drop(store);

        // 停机前没有读取终态：新宿主仍能从原生回执恢复公开历史和下载路径。
        let mut store = Store::for_user()?;
        let manager = self::manager(&store, &fixture)?;
        store.sync_launchers(&manager)?;
        // 重放必须摘去原身份，不能使同一任务再次进入活动页。
        assert!(store.find_launcher(id)?.is_none());
        let (history, revision) = store.history_page(None)?;
        let target = destination(&dirs, id);
        assert_history(&history[0], id, &target)?;
        assert_redirects(&fixture, &store.root, id)?;

        // 缓存损坏允许另起任务，已存在的玩家文件不准覆盖。
        let receipt = store.matching_launcher(&manager, RELEASE)?.unwrap();
        assert!(verified(&receipt, &dirs, (SIZE, &proof))?);
        let written = fs::write(&target, vec![0; SIZE as usize]);
        // 即使保持原长度，损坏的正文也不能仅凭文件名或尺寸被重用。
        written?;
        assert!(!verified(&receipt, &dirs, (SIZE, &proof))?);
        store.clear_history()?;
        let (history, cleared) = store.history_page(None)?;
        assert!(history.is_empty() && cleared > revision);
        assert!(store.public(id)?.history_cleared);
        let retry = store.submit_launcher(&manager, &dirs, media(fixture.url(1, "/start?channel=public"), SIZE, proof))?;
        assert_ne!(retry.job_id, id);
        assert_eq!(wait(&manager, retry.job_id)?.phase, Phase::Completed);
        let previous = fs::read(target)?;
        assert!(previous.iter().all(|byte| *byte == 0));
        Ok(())
    })
}

// 传输在业务结算前已停；活动记录仍只保留重启关联所需的四个字段。
fn assert_active_record(store: &mut Store, id: i64) -> io::Result<()> {
    let sql = "SELECT record FROM download_tasks WHERE job_id=?1 AND kind=?2";
    let record: String = store.connection()?.query_row(sql, params![id, KIND], |row| row.get(0)).map_err(io::Error::other)?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&record)?,
        serde_json::json!({
            "id": id, "release_id": RELEASE, "filename": FILENAME, "size": SIZE
        })
    );
    Ok(())
}

// 公开路径必须是完整回执的文件，不给已验证正文加 Linux 执行位。
fn assert_history(row: &DownloadJob, id: i64, target: &Path) -> io::Result<()> {
    assert_eq!((row.job_id, row.phase.as_str(), row.received), (id, "complete", SIZE));
    let json = serde_json::to_value(row)?;
    assert_eq!(json["jobId"], id.to_string());
    assert_eq!(json["kind"], "launcherInstaller");
    assert_eq!(json["releaseId"], RELEASE);
    assert_eq!(json["destinationPath"], target.to_str().unwrap());
    assert_eq!(fs::metadata(target)?.permissions().mode() & 0o111, 0);
    Ok(())
}

fn assert_redirects(fixture: &Fixture, root: &Path, id: i64) -> io::Result<()> {
    let directory = task_cache::task_dir(root, id)?;
    // 仅固定入口可以进入持久日志；签名地址和区间身份都必须消失。
    for file in fs::read_dir(directory)? {
        let file = file?;
        let text = fs::read_to_string(file.path())?;
        assert!(!text.contains("transient-"), "{}", file.path().display());
        assert!(!file.file_name().to_string_lossy().starts_with("layout-"));
    }
    let requests = fs::read_to_string(fixture.path("requests.jsonl"))?;
    // 第一次跳转被 403 拒绝，第二次必须是固定入口而非已过期地址。
    assert_eq!(requests.matches("/start?channel=public").count(), 2);
    for line in requests.lines().filter(|line| line.contains("\"event\": \"request\"")) {
        assert!(line.contains(r#""method": "GET", "range": null"#), "{line}");
    }
    Ok(())
}

#[test]
fn launcher_installer_rejects_invalid_sources_and_unverified_bodies() -> io::Result<()> {
    let name = concat!(module_path!(), "::launcher_installer_rejects_invalid_sources_and_unverified_bodies");
    in_test_home(name.trim_start_matches("ssmt4_linux::"), || {
        let fixture = Fixture::new("{}")?;
        let downgrade = serde_json::json!({"/downgrade": [{"status": 302, "headers": [["Location", fixture.url(0, "/file")]]}]});
        let script = fs::write(fixture.path("scenario.json"), downgrade.to_string());
        script?;
        let mut store = Store::for_user()?;
        let manager = manager(&store, &fixture)?;
        let dirs = UserDirs::current()?;
        for (url, size, digest, reason) in [
            (fixture.url(0, "/file"), SIZE, expected(), "HTTPS"),
            (fixture.url(1, "/downgrade"), SIZE, expected(), "HTTPS"),
            (fixture.url(1, "/file"), SIZE - 1, expected(), "长度"),
            (fixture.url(1, "/file"), SIZE, [0; 32], "SHA-256"),
        ] {
            assert_failed(&mut store, (&manager, &dirs), (media(url, size, digest), reason))?;
        }
        // 初始明文地址和 HTTPS 降级都不能发送明文 HTTP。
        let requests = fs::read_to_string(fixture.path("requests.jsonl"))?;
        assert!(!requests.contains(r#""scheme": "http""#));
        Ok(())
    })
}

fn assert_failed(store: &mut Store, (manager, dirs): (&DownloadManager, &UserDirs), (media, reason): (Artifact, &str)) -> io::Result<()> {
    let row = store.submit_launcher(manager, dirs, media)?;
    // 入队本身可拒绝非法源；进入调度器的其余错误必须走失败终态。
    if row.phase != "failed" {
        assert_eq!(wait(manager, row.job_id)?.phase, Phase::Failed);
        assert_eq!(store.launcher_job(manager, row.job_id)?.unwrap().phase, "failed");
    }
    let row = store.public(row.job_id)?;
    assert_eq!(row.phase, "failed");
    let error = row.error.as_deref().unwrap();
    assert!(error.contains(reason), "{error}");
    assert!(!destination(dirs, row.job_id).exists());
    Ok(())
}

#[test]
fn launcher_installer_network_pause_can_resume_the_same_job() -> io::Result<()> {
    let name = concat!(module_path!(), "::launcher_installer_network_pause_can_resume_the_same_job");
    in_test_home(name.trim_start_matches("ssmt4_linux::"), || {
        let fixture = Fixture::new(r#"{"/busy":[{"status":429,"headers":[["Retry-After","100000000000000000"]]},{}]}"#)?;
        let mut store = Store::for_user()?;
        let manager = manager(&store, &fixture)?;
        let dirs = UserDirs::current()?;
        let row = store.submit_launcher(&manager, &dirs, media(fixture.url(1, "/busy"), SIZE, expected()))?;
        let id = row.job_id;
        // 不可表示的 Retry-After 会立即耗尽本轮额度，不用等待人工设置的超时。
        assert_eq!(wait(&manager, id)?.phase, Phase::Paused);
        manager.shutdown().map_err(io::Error::other)?;
        // 暂停意图由传输日志恢复，而不是靠业务回执填回一个假的活动任务。
        let manager = self::manager(&store, &fixture)?;
        let receipt = store.matching_launcher(&manager, RELEASE)?.unwrap();
        assert_eq!(receipt.job_id, id);
        assert_eq!(receipt.phase, "paused");
        let active = store.active_launchers(&manager, None)?;
        assert_eq!(active[0].phase, "paused");
        assert!(active[0].error.as_deref().unwrap().contains("429"));
        assert!(store.history_page(None)?.0.is_empty());
        store.clear_history()?;
        assert_eq!(store.active_launchers(&manager, None)?[0].phase, "paused");
        assert_eq!(store.control_launcher(&manager, id, Control::Resume)?.unwrap().job_id, id);
        assert_eq!(wait(&manager, id)?.phase, Phase::Completed);
        assert_eq!(store.launcher_job(&manager, id)?.unwrap().phase, "complete");
        Ok(())
    })
}
