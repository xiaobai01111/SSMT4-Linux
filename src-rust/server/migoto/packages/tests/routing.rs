//! 从父任务日志恢复，不依赖原进程内存或后来修改的活动清单。

use super::*;
use crate::server::{
    download::{MemberPlan, object_identity},
    migoto::downloads::Frozen,
};

#[test]
fn pending_job_keeps_its_original_pin_after_restart_and_source_change() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let cache = data.path().join("cache");
    fs::create_dir_all(cache.join("1"))?;
    write_manifest(&path, package(TAG, 42, [1; 32]))?;
    let (_, selected) = requested_install(data.path(), PACKAGE_ID, TAG)?;
    Frozen::new_queued(&cache, 1, (selected, TAG))?;
    // 标签不变而摘要变化时，不能把新 ZIP 当成此前提交的同一附件。
    write_manifest(&path, package(TAG, 84, [2; 32]))?;
    let mut queued = Frozen::find(&cache, 1)?.context("未恢复排队意图")?;
    let old = queued.resolve_package(data.path())?.context("初次传输没有计划")?;
    queued.freeze(old, 2)?;
    let resumed = Frozen::load(&cache, 1)?.spec(0)?;
    assert_eq!((resumed.expected_length, resumed.sha256), (Some(42), Some([1; 32])));
    let (_, selected) = requested_install(data.path(), PACKAGE_ID, TAG)?;
    let new = resolve_unless_cached(data.path(), (PACKAGE_ID, TAG), Some(selected))?.context("新提交没有计划")?;
    let new = new.spec(0, data.path().join("next.zip"))?;
    assert_eq!((new.expected_length, new.sha256), (Some(84), Some([2; 32])));
    // 旧版只排过队又没有缓存的记录不能证明它想获取哪份包。
    rejects(resolve_unless_cached(data.path(), (PACKAGE_ID, TAG), None), "请重新提交下载")?;
    Ok(())
}

#[test]
fn old_frozen_record_keeps_its_original_digest_and_download_address() -> anyhow::Result<()> {
    let cache = tempfile::tempdir()?;
    let task = cache.path().join("1");
    fs::create_dir(&task)?;
    // 按旧字段顺序保存独立夹具，不能用新结构生成旧记录的摘要。
    let package = r#"{"source":"demo","repo":"Studio/Demo","version":"v1","published_at":"2026-01-01","zip":{"name":"Demo-v1.zip","size":7,"sha256":null},"manifest":null}"#;
    let digest = hex(Sha256::digest(format!("[{package},2]")));
    let package: Value = serde_json::from_str(package)?;
    let record = json!({"id":1,"directory":object_identity(&open_existing(&task)?)?,"source":"demo","version":"v1",
        "phase":"paused","error":null,"plan":{"first":2,"digest":digest,"package":package}});
    // 目录身份来自实际任务目录；恢复时必须同时通过身份和旧格式的摘要校验。
    let saved = fs::write(task.join("migoto.json"), serde_json::to_vec(&record)?);
    saved.context("写入升级前的冻结任务")?;
    let job = Frozen::load(cache.path(), 1)?;
    assert_eq!(job.digest(), digest);
    assert_eq!(job.spec(0)?.sources, ["https://github.com/Studio/Demo/releases/download/v1/Demo-v1.zip"]);
    Ok(())
}

#[test]
fn active_manifest_cannot_reauthorize_a_protected_download_origin() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let route = r#"[github_releases]
releases_url = "https://index.example/{repo}"
release_url = "https://index.example/{repo}/{tag}"
download_url = "https://cdn.example/{repo}/{tag}/{name}"
"#;
    write_manifest(&manifest(data.path())?, format!("{route}{}", package(TAG, 42, [1; 32])))?;
    // 即使固定版本、摘要和仓库名都正确，活动配置也不能为自己核准新的发行站点。
    rejects(requested_install(data.path(), PACKAGE_ID, TAG), "固定的官方 ZIP")?;
    Ok(())
}
