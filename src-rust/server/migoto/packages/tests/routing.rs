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

#[test]
fn missing_routes_allow_local_reads_and_frozen_jobs_but_not_new_requests() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let archive = zip_body(b"local")?;
    let pin = package(TAG, archive.len() as u64, Sha256::digest(&archive).into());
    write_manifest(&path, &pin)?;
    let (_, selected) = requested_install(data.path(), PACKAGE_ID, TAG)?;
    // 旧映射与固定来源仍能完整校验。远端发行列表和新计划均不得借用旧路由。
    let legacy = format!("{ZZMI}{pin}");
    fs::write(&path, &legacy)?;
    assert_eq!(sources::parse_importers(legacy.as_bytes())?.len(), 1);
    assert_eq!(lookup(data.path(), "local")?, json!([]));
    rejects(lookup(data.path(), "releases"), "[github_releases]")?;
    rejects(requested_install(data.path(), PACKAGE_ID, TAG), "[github_releases]")?;
    rejects(resolve_unless_cached(data.path(), (PACKAGE_ID, TAG), None), "未记录发行来源")?;
    // 旧任务按入队时的模板冻结，发布后照常离线取件、补登记，不必重下。
    let plan = resolve_unless_cached(data.path(), (PACKAGE_ID, TAG), Some(selected))?.context("缺少计划")?;
    let root = open_existing(data.path())?;
    publish(&root, &plan, vec![body(&archive)?])?;
    assert!(requested_install(data.path(), PACKAGE_ID, TAG)?.0);
    // 部署实际消费的文件必须来自原始归档，不能只看列表命中。
    let contents = fs::read(pinned_files(data.path(), PACKAGE_ID, TAG)?.join("package.ini"))?;
    assert_eq!(contents, b"local");
    assert!(resolve_unless_cached(data.path(), (PACKAGE_ID, TAG), None)?.is_none());
    assert_eq!(lookup(data.path(), "local")?[0]["version"], TAG);
    Ok(())
}

#[test]
fn incomplete_repository_routes_identify_the_rejected_template() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let pin = package(TAG, 41, [5; 32]);
    // 每一个模板都不可省略，也不能由其他模板补全。
    for field in ["releases_url", "release_url", "download_url"] {
        let lines: Vec<_> = RELEASES.lines().filter(|line| !line.starts_with(field)).collect();
        for replacement in ["".to_owned(), format!("{field}='https://test.invalid/without-slots'")] {
            fs::write(&path, format!("{}\n{replacement}\n{pin}", lines.join("\n")))?;
            rejects(lookup(data.path(), "releases"), field)?;
            rejects(requested_install(data.path(), PACKAGE_ID, TAG), field)?;
        }
    }
    Ok(())
}

#[test]
fn approved_direct_installers_need_no_repository_templates() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let policy: toml::Table = crate::server::migoto::catalog_fixture()?;
    let id = sources::RESHADE_ADDON;
    // 读取随包授权条目并只投影直接附件。活动资源中没有任何 GitHub 来源。
    let entries = policy["sources"].as_array().context("随包授权缺少 sources")?;
    let row = entries.iter().find(|s| s["id"].as_str() == Some(id)).context("缺少 ReShade 授权")?;
    let direct = toml::Table::from_iter([("sources".into(), toml::Value::Array(vec![row.clone()]))]);
    fs::write(&path, toml::to_string(&direct)?)?;
    let version = row["pinned"]["version"].as_str().unwrap();
    // 首次查询只返回批准的版本，不访问上游。
    let rows = releases(data.path(), id)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].version.version, version);
    let (_, selected) = requested_install(data.path(), id, version)?;
    let plan = resolve_unless_cached(data.path(), (id, version), Some(selected))?.context("缺少直接附件计划")?;
    // 授权通过的直接地址不应先拼接到 GitHub URL 上。
    assert_eq!(plan.spec(0, data.path().join("installer"))?.sources, [row["pinned"]["direct"]["url"].as_str().unwrap()]);
    Ok(())
}
