//! 用活动清单和本地缓存验证固定发行包，不请求 GitHub。
//! 正向发布和拒绝路径都使用实际 ZIP；不把编造的终态当作安装。

mod compiler;
mod overtone;
mod reuse;
mod routing;
mod wwmi;

use super::*;
use crate::{checksum::hex, server::filesystem::open_existing};
use anyhow::Context as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fmt::Display, fs, io::Cursor};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

// 下载来源独立于游戏，且上游只有这一条受信的附件命名规则。
const PACKAGE_SOURCE: &str = r#"
[[sources]]
id = "projectbunny"
name = "ProjectBunny"
repo = "StarBobis/ProjectBunny"
provider = "github_releases"
[sources.assets]
x86_64 = ["ProjectBunny-PACKAGE-{tag}.zip"]
"#;
// 启动 DLL 的固定摘要与下载 ZIP 的摘要独立，不能互作凭据。
const DLL: &str = r#"
[sources.dx12]
argument = "-use-d3d12"
version = "v7.4.2"
sha256 = "9f76b68a869246cd40b506d91acfc8ca7ead2dbce10239e3406f9eb5da94c9ad"
"#;
// 游戏 ID 故意不使用正式值，证明兼容性按导入器登记决定。
const WWMI: &str = r#"
[[sources]]
id = "wwmi"
name = "WWMI"
repo = "SpectrumQT/WWMI-Package"
game_id = "waves-fixture"
"#;
// 状态必须待在只读元数据里，不能让旧启动入口看到后端字段。
const WWMI_STATUS: &str = r#"
[sources.dx12_status]
importer = "wwmi-dx12-rt"
version = "v1.0.8"
"#;
const ZZMI: &str = r#"
[[sources]]
id = "zzmi"
name = "ZZMI"
repo = "leotorrez/ZZMI-Package"
game_id = "zenless-fixture"
"#;
// 使用虚构且可更新的发行标签，避免校验代码误绑定到真实版本。
const TAG: &str = "v7.4.2";
const NEXT: &str = "v7.4.3";
const PUBLISHED_AT: &str = "2025-06-18T08:06:04Z";
const PACKAGE_ID: &str = "projectbunny";

fn package(tag: &str, size: u64, digest: [u8; 32]) -> String {
    format!(
        "{PACKAGE_SOURCE}[sources.pinned]\nversion = '{tag}'\nsize = {size}\nsha256 = '{}'\npublished_at = '{PUBLISHED_AT}'\n",
        hex(digest)
    )
}

// 和宿主一样从活动资源目录读取，不设置共享进程环境。
pub(super) fn manifest(data: &Path) -> io::Result<PathBuf> {
    let dir = data.join("resource/3DMigoto");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("sources.toml"))
}

// 需要发起新请求的夹具显式提供三种模板，历史缺表测试直接写旧字节。
const RELEASES: &str = r#"[github_releases]
releases_url = "https://api.github.com/repos/{repo}/releases"
release_url = "https://api.github.com/repos/{repo}/releases/tags/{tag}"
download_url = "https://github.com/{repo}/releases/download/{tag}/{name}"
"#;

pub(super) fn write_manifest(path: &Path, contents: impl AsRef<str>) -> anyhow::Result<()> {
    let contents = contents.as_ref();
    let prefix = if contents.contains("[github_releases]") { "" } else { RELEASES };
    let written = fs::write(path, format!("{prefix}{contents}"));
    written.with_context(|| format!("写入测试清单 {}", path.display()))
}

fn lookup(data: &Path, action: &str) -> anyhow::Result<Value> {
    let request = Request { source: PACKAGE_ID.into(), version: None };
    // 用正式响应选择取得结果，不在测试里自行重建目录列表。
    Ok(serde_json::to_value(package_rows(data, action, request)?)?)
}

// 不压缩确保换内容后字节数不变，能单独检验摘要边界。
fn zip_body(payload: &[u8]) -> anyhow::Result<Vec<u8>> {
    zip_entries(&[("package.ini", payload)])
}

fn zip_entries(entries: &[(&str, &[u8])]) -> anyhow::Result<Vec<u8>> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, payload) in entries {
        writer.start_file(name, SimpleFileOptions::default().compression_method(CompressionMethod::Stored))?;
        writer.write_all(payload)?;
    }
    Ok(writer.finish()?.into_inner())
}

// 发布器收到的是同一打开句柄，不应依赖来处已将偏移复位。
fn body(bytes: &[u8]) -> io::Result<std::fs::File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(bytes)?;
    Ok(file)
}

// 区分预期的边界拒绝和测试环境故障；不能只断言操作失败。
fn rejects<T, E: Display>(result: Result<T, E>, reason: &str) -> anyhow::Result<()> {
    let error = match result {
        Err(error) => error,
        Ok(_) => anyhow::bail!("应拒绝操作：{reason}"),
    };
    anyhow::ensure!(error.to_string().contains(reason), "应报告 {reason}，实际为 {error}");
    Ok(())
}

#[test]
fn project_bunny_snapshot_does_not_grant_wwmi_dx12() -> anyhow::Result<()> {
    use super::super::{database, snapshot, sources::parse_importers};

    let data = tempfile::tempdir()?;
    let db = database::Database::open_at(&data.path().join("db.sqlite3"))?;
    let db = db.read_connection()?;
    let view = |manifest: &str| -> anyhow::Result<Value> {
        let importers = parse_importers(manifest.as_bytes())?;
        Ok(serde_json::to_value(snapshot(db, data.path().into(), importers)?)?)
    };
    // 无包的旧清单仍能显示独立 DLL 配置。
    let old = view(&format!("{WWMI}{ZZMI}{DLL}"))?;
    let old_dx12 = &old["importers"][1]["dx12"];
    let legacy_metadata = (old["importers"][0].get("dx12Status"), old_dx12.get("package"));
    assert_eq!(legacy_metadata, (None, None));
    let mapping = format!("{WWMI}{WWMI_STATUS}{ZZMI}{DLL}");
    let pin = package(TAG, 42, [1; 32]);
    let active = view(&format!("{mapping}{pin}"))?;
    // 游戏状态不会带来启动授权，独立包也不会出现在游戏列表。
    let wwmi = &active["importers"][0];
    assert_eq!(wwmi["id"], "wwmi");
    let wwmi_backends = (wwmi.get("dx12"), wwmi.get("wwmiDx12"));
    assert_eq!(wwmi_backends, (None, None));
    assert_eq!(wwmi["dx12Status"], json!({"importer":"wwmi-dx12-rt", "version":"v1.0.8"}));
    let zzmi = &active["importers"][1];
    let zzmi_status = zzmi.get("dx12Status");
    assert!(zzmi_status.is_none());
    let mut dx12 = old_dx12.clone();
    dx12["package"] = json!(PACKAGE_ID);
    assert_eq!(zzmi["dx12"], dx12);
    assert_eq!(active["importers"].as_array().map(Vec::len), Some(2));
    // 不再匹配当前固定包时，原来的启动字段应完整保留。
    let next = package(NEXT, 43, [2; 32]);
    assert_eq!(&view(&format!("{mapping}{next}"))?["importers"][1]["dx12"], old_dx12);

    // 状态和托管包备注都不能放宽旧 DX12 表的字段边界。
    for (invalid, reason) in [
        (format!("{WWMI}{DLL}").replace("game_id = \"waves-fixture\"", ""), "ProjectBunny DX12"),
        (format!("{WWMI}{WWMI_STATUS}{DLL}{pin}"), "ProjectBunny DX12"),
        (format!("{ZZMI}{WWMI_STATUS}").replace("v1.0.8", "latest"), "WWMI-DX12-RT 状态"),
        (format!("{WWMI}{WWMI_STATUS}argument = '-use-d3d12'\n"), "argument"),
        (format!("{mapping}package = 'projectbunny'\n{pin}"), "package"),
    ] {
        rejects(parse_importers(invalid.as_bytes()), reason)?;
    }
    // 显示状态只绑定合法游戏，不根据导入器名称决定协议。
    let renamed = view(&format!("{ZZMI}{WWMI_STATUS}{WWMI}{DLL}"))?;
    assert_eq!(renamed["importers"][0]["dx12Status"]["version"], "v1.0.8");
    let denied_original = renamed["importers"][0].get("wwmiDx12");
    assert!(denied_original.is_none());
    assert_eq!(renamed["importers"][1]["dx12"]["importer"], PACKAGE_ID);
    Ok(())
}

#[test]
fn project_bunny_queue_rejects_unapproved_tags_and_sources() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let digest = [1; 32];
    let hash = hex(digest);
    let pin = package(TAG, 42, digest);
    write_manifest(&path, &pin)?;
    assert!(!requested_install(data.path(), PACKAGE_ID, TAG)?.0);
    // 合法但未登记的标签不能直接进队列；路径形式更早就被拒绝。
    for (version, reason) in [
        (NEXT, "不支持所请求的发行标签"),
        ("V7.4.2", "不支持所请求的发行标签"),
        ("v7.4.2+other", "不支持所请求的发行标签"),
        ("../v7.4.2", "发行标签无效"),
    ] {
        rejects(requested_install(data.path(), PACKAGE_ID, version), reason)?;
        rejects(resolve_unless_cached(data.path(), (PACKAGE_ID, version), None), reason)?;
    }
    // 无效固定值不能退化为远程发行列表或普通无摘要下载。
    let official_zip = "ProjectBunny 必须使用固定的官方 ZIP";
    for (invalid, reason) in [
        (PACKAGE_SOURCE.to_owned(), official_zip),
        (pin.replace(PACKAGE_ID, "other"), "之外的来源不能登记固定的官方 ZIP"),
        (pin.replace("StarBobis/ProjectBunny", "Other/ProjectBunny"), official_zip),
        (pin.replace("ProjectBunny-PACKAGE-{tag}.zip", "ProjectBunny-{tag}.zip"), official_zip),
        (package("v7.4.2-beta", 42, digest), official_zip),
        (package(TAG, 0, digest), official_zip),
        (package(TAG, ZIP_LIMIT + 1, digest), official_zip),
        (pin.replace(hash.as_str(), "abc"), "摘要长度无效"),
        (pin.replace(hash.as_str(), &"z".repeat(64)), "SHA-256 必须使用十六进制"),
        (pin.replace(PUBLISHED_AT, "invalid"), official_zip),
    ] {
        write_manifest(&path, &invalid)?;
        rejects(requested_install(data.path(), PACKAGE_ID, TAG), reason)?;
        rejects(lookup(data.path(), "releases"), reason)?;
    }
    Ok(())
}

#[test]
fn project_bunny_reopens_and_publishes_the_frozen_zip_after_pin_changes() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let zip = zip_body(b"fixture")?;
    let digest: [u8; 32] = Sha256::digest(&zip).into();
    let size = zip.len() as u64;
    // 先保存传输计划，再换活动标签，区分续传与新请求所用的凭据。
    write_manifest(&path, package(TAG, size, digest))?;
    assert_eq!(
        lookup(data.path(), "releases")?,
        json!([{
            "version": TAG, "size": size, "publishedAt": PUBLISHED_AT, "downloadable": true, "sha256": hex(digest),
        }])
    );
    assert_eq!(lookup(data.path(), "local")?, json!([]));
    let (_, selected) = requested_install(data.path(), PACKAGE_ID, TAG)?;
    let frozen =
        serde_json::to_value(resolve_unless_cached(data.path(), (PACKAGE_ID, TAG), Some(selected))?.context("首次准备 ZIP 时缓存应为空")?)?;

    write_manifest(&path, package(NEXT, 42, [2; 32]))?;
    rejects(requested_install(data.path(), PACKAGE_ID, TAG), "不支持所请求的发行标签")?;
    assert_eq!(
        lookup(data.path(), "releases")?,
        json!([{
            "version": NEXT, "size": 42, "publishedAt": PUBLISHED_AT, "downloadable": true, "sha256": hex([2; 32]),
        }])
    );
    let plan: PackagePlan = serde_json::from_value(frozen.clone())?;
    // 恢复只使用冻结的边界和官方附件名，不查询新的发行列表。
    let spec = plan.spec(0, data.path().join("archive.zip"))?;
    assert_eq!(spec.sources, ["https://github.com/StarBobis/ProjectBunny/releases/download/v7.4.2/ProjectBunny-PACKAGE-v7.4.2.zip"]);
    assert_eq!(spec.expected_length, Some(size));
    assert_eq!(spec.sha256, Some(digest));
    assert_eq!(plan.members(), 1);
    // 已冻结并不代表可以信任损坏的计划记录。
    for (field, replacement) in [
        ("/repo", json!("Other/ProjectBunny")),
        ("/zip/name", json!("ProjectBunny-v7.4.2.zip")),
        ("/zip/size", json!(ZIP_LIMIT + 1)),
        ("/zip/sha256", Value::Null),
        ("/version", json!(NEXT)),
    ] {
        let mut changed = frozen.clone();
        *changed.pointer_mut(field).with_context(|| format!("冻结计划夹具没有字段 {field}"))? = replacement;
        let changed: PackagePlan = serde_json::from_value(changed)?;
        rejects(changed.spec(0, data.path().join("archive.zip")), "发行计划")?;
    }

    // 旧计划的原始 ZIP 仍可发布为托管包，不需要重新固定该标签。
    publish(&open_existing(data.path())?, &plan, vec![body(&zip)?])?;
    assert!(contains_plan(data.path(), &plan)?);
    let version = data.path().join("3DMigoto/packages/projectbunny").join(TAG);
    let payload = fs::read(version.join("files/package.ini"))?;
    assert_eq!(payload, b"fixture");
    write_manifest(&path, package(TAG, size, digest))?;
    assert!(requested_install(data.path(), PACKAGE_ID, TAG)?.0);
    // 清单离线时只影响发现，不影响读取已发布的历史收据。
    fs::remove_file(path)?;
    rejects(lookup(data.path(), "releases"), "sources.toml")?;
    assert_eq!(lookup(data.path(), "local")?, json!([{"version":TAG,"size":size,"publishedAt":PUBLISHED_AT,"sha256":hex(digest)}]));
    Ok(())
}

#[test]
fn project_bunny_same_tag_reissue_does_not_reuse_or_replace_a_different_zip() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let original = zip_body(b"first")?;
    let reissued = zip_body(b"other")?;
    let size = original.len() as u64;
    assert_eq!(size, reissued.len() as u64);
    let original_digest: [u8; 32] = Sha256::digest(&original).into();
    let reissued_digest: [u8; 32] = Sha256::digest(&reissued).into();
    write_manifest(&path, package(TAG, size, original_digest))?;
    let original_plan = resolve(request_source(data.path(), PACKAGE_ID, TAG)?, TAG)?;
    write_manifest(&path, package(TAG, size, reissued_digest))?;
    let reissued_plan = resolve(request_source(data.path(), PACKAGE_ID, TAG)?, TAG)?;

    // 两份计划均冻结后，先完成的版本不可被另一份同名 ZIP 覆盖或冒领。
    let root = open_existing(data.path())?;
    publish(&root, &original_plan, vec![body(&original)?])?;
    assert!(contains_plan(data.path(), &original_plan)?);
    let conflict = "缓存收据与所请求的 ZIP 不符";
    rejects(contains_plan(data.path(), &reissued_plan), conflict)?;
    rejects(requested_install(data.path(), PACKAGE_ID, TAG), conflict)?;
    rejects(publish(&root, &reissued_plan, vec![body(&reissued)?]), conflict)?;
    let version = data.path().join("3DMigoto/packages/projectbunny").join(TAG);
    let payload = fs::read(version.join("files/package.ini"))?;
    assert_eq!(payload, b"first");
    // 桌面必须能分辨同名条目的两份摘要，而不是认为新包已装。
    assert_eq!(lookup(data.path(), "local")?[0]["sha256"], hex(original_digest));
    assert_eq!(lookup(data.path(), "releases")?[0]["sha256"], hex(reissued_digest));
    Ok(())
}

#[test]
fn project_bunny_publication_rejects_short_and_equal_length_corruption() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let original = zip_body(b"first")?;
    // 替换包本身也是合法 ZIP，不能靠解包错误碰巧挡住它。
    let altered = zip_body(b"other")?;
    assert_eq!(altered.len(), original.len());
    write_manifest(&manifest(data.path())?, package(TAG, original.len() as u64, Sha256::digest(original).into()))?;
    let plan = resolve(request_source(data.path(), PACKAGE_ID, TAG)?, TAG)?;
    let root = open_existing(data.path())?;
    for (bytes, reason) in [(&altered[..altered.len() - 1], "下载长度不符"), (altered.as_slice(), "SHA-256 不匹配")] {
        rejects(publish(&root, &plan, vec![body(bytes)?]), reason)?;
        // 摘要或长度失败必须在暂存目录创建之前停止。
        assert!(!data.path().join("3DMigoto/packages/projectbunny").exists());
        assert!(!contains_plan(data.path(), &plan)?);
    }
    Ok(())
}
